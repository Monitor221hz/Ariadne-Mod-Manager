use std::collections::HashMap;
use std::sync::Arc;

use parking_lot::Mutex;
use pumps::{Concurrency, Pipeline};
use thiserror::Error;
use tokio::runtime::Handle;
use tokio::sync::mpsc::error::TrySendError;
use tokio::sync::{broadcast, mpsc, watch};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::manager::DownloadManager;
use crate::types::{Download, DownloadId, DownloadProgress, DownloadRequest, Status};

#[derive(Debug, Clone)]
pub struct QueueOptions {
    pub max_parallel_jobs: usize,
    pub job_channel_cap: usize,
    pub report_channel_cap: usize,
}

impl Default for QueueOptions {
    fn default() -> Self {
        Self {
            max_parallel_jobs: 3,
            job_channel_cap: 64,
            report_channel_cap: 256,
        }
    }
}

#[derive(Debug, Clone)]
pub enum QueueReport {
    Queued(Download),
    Started(Download),
    Progress(DownloadProgress),
    Completed(Download),
}

#[derive(Debug, Error)]
pub enum EnqueueError {
    #[error("queue is full")]
    Full,
    #[error("queue is shut down")]
    Closed,
    #[error("sender was disconnected")]
    Disconnected,
}

struct QueuedJob {
    request: DownloadRequest,
    cancel: CancellationToken,
}

#[derive(Clone)]
struct Worker {
    runtime: Handle,
    manager: Arc<DownloadManager>,
    jobs: Arc<Mutex<HashMap<DownloadId, Download>>>,
    reports: broadcast::Sender<QueueReport>,
}

pub struct DownloadQueue {
    enqueue_tx: Option<mpsc::Sender<QueuedJob>>,
    pipeline: Option<JoinHandle<Result<(), tokio::task::JoinError>>>,
    drain: Option<JoinHandle<()>>,
    jobs: Arc<Mutex<HashMap<DownloadId, Download>>>,
    tokens: Arc<Mutex<HashMap<DownloadId, CancellationToken>>>,
    reports: broadcast::Sender<QueueReport>,
}

impl DownloadQueue {
    pub fn new(runtime: &Handle, manager: Arc<DownloadManager>, options: QueueOptions) -> Self {
        let (jtx, jrx) = mpsc::channel::<QueuedJob>(options.job_channel_cap);
        let jobs: Arc<Mutex<HashMap<DownloadId, Download>>> = Mutex::new(HashMap::new()).into();
        let tokens: Arc<Mutex<HashMap<DownloadId, CancellationToken>>> =
            Mutex::new(HashMap::new()).into();
        let (etx, _) = broadcast::channel::<QueueReport>(options.report_channel_cap);
        let state = Worker {
            runtime: runtime.clone(),
            manager,
            jobs: jobs.clone(),
            reports: etx.clone(),
        };
        let worker = move |job: QueuedJob| {
            let state = state.clone();
            async move { state.run_job(job).await }
        };
        let (finished_rx, pipeline_fut) = Pipeline::from(jrx)
            .map(
                worker,
                Concurrency::concurrent_unordered(options.max_parallel_jobs),
            )
            .build();
        let pipeline = runtime.spawn(pipeline_fut);
        let drain = runtime.spawn(Self::drain_finished(
            finished_rx,
            tokens.clone(),
            etx.clone(),
        ));
        Self {
            enqueue_tx: Some(jtx),
            pipeline: Some(pipeline),
            drain: Some(drain),
            jobs,
            tokens,
            reports: etx,
        }
    }

    pub fn enqueue(&self, request: DownloadRequest) -> Result<DownloadId, EnqueueError> {
        let id = request.id;
        let cancel = CancellationToken::new();
        self.tokens.lock().insert(id, cancel.clone());
        let download = Download::new(request.clone());
        self.jobs.lock().insert(id, download.clone());
        let job = QueuedJob { request, cancel };
        let result = if let Some(etx) = self.enqueue_tx.as_ref() {
            match etx.try_send(job) {
                Err(e) => match e {
                    TrySendError::Closed(_) => Err(EnqueueError::Closed),
                    TrySendError::Full(_) => Err(EnqueueError::Full),
                },
                Ok(_) => Ok(id),
            }
        } else {
            Err(EnqueueError::Disconnected)
        };
        if result.is_err() {
            self.tokens.lock().remove(&id);
            self.jobs.lock().remove(&id);
            return result;
        }
        let _ = self.reports.send(QueueReport::Queued(download));
        result
    }

    pub fn cancel(&self, id: DownloadId) -> bool {
        match self.tokens.lock().get(&id) {
            None => false,
            Some(j) => {
                j.cancel();
                true
            }
        }
    }

    pub fn jobs(&self) -> Vec<Download> {
        let mut vec = self
            .jobs
            .lock()
            .values()
            .cloned()
            .collect::<Vec<Download>>();
        vec.sort_by_key(|d| d.request.queued);
        vec
    }

    pub fn subscribe(&self) -> broadcast::Receiver<QueueReport> {
        self.reports.subscribe()
    }

    pub async fn shutdown(mut self) {
        drop(self.enqueue_tx.take());
        self.tokens.lock().iter().for_each(|t| t.1.cancel());
        if let Some(pipeline) = self.pipeline.take() {
            drop(pipeline.await);
        }
        if let Some(drain) = self.drain.take() {
            drop(drain.await);
        }
    }

    async fn drain_finished(
        mut finished_rx: mpsc::Receiver<Download>,
        tokens: Arc<Mutex<HashMap<DownloadId, CancellationToken>>>,
        reports: broadcast::Sender<QueueReport>,
    ) {
        while let Some(download) = finished_rx.recv().await {
            tokens.lock().remove(&download.request.id);
            let _ = reports.send(QueueReport::Completed(download));
        }
    }
}

impl Worker {
    async fn run_job(self, job: QueuedJob) -> Download {
        let id = job.request.id;
        let mut download = Download::new(job.request.clone());
        if job.cancel.is_cancelled() {
            download.status = Status::Cancelled;
            self.jobs.lock().insert(id, download.clone());
            return download;
        } else {
            download.status = Status::Running;
        }
        let (progress_tx, mut progress_rx) = watch::channel(DownloadProgress::new(id));
        let _ = self.reports.send(QueueReport::Started(download));
        let reports = self.reports;
        let _ = self.runtime.spawn(async move {
            loop {
                let _ = match progress_rx.changed().await {
                    Ok(_) => reports.send(QueueReport::Progress(*progress_rx.borrow_and_update())),
                    Err(_) => break,
                };
            }
        });
        let download = self
            .manager
            .download(job.request, job.cancel, &progress_tx)
            .await;
        drop(progress_tx);
        self.jobs.lock().insert(id, download.clone());
        download
    }
}

impl Drop for DownloadQueue {
    fn drop(&mut self) {
        self.tokens.lock().iter().for_each(|c| c.1.cancel());
        if let Some(pipeline) = self.pipeline.take() {
            let _ = pipeline.abort();
        }

        if let Some(drain) = self.drain.take() {
            let _ = drain.abort();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manager::ManagerOptions;
    use crate::types::{DownloadId, Status};
    use camino::Utf8Path;
    use reqwest::Url;
    use std::collections::HashSet;
    use std::time::Duration;
    use tempfile::{TempDir, tempdir};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};

    struct StubState {
        body: Arc<[u8]>,
        gated: bool,
        started: Mutex<HashSet<String>>,
        released: Mutex<HashSet<String>>,
    }

    struct StubServer {
        url: String,
        state: Arc<StubState>,
        _accept: JoinHandle<()>,
    }

    impl StubServer {
        async fn start(body: Vec<u8>, gated: bool) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let state = Arc::new(StubState {
                body: body.into(),
                gated,
                started: Mutex::new(HashSet::new()),
                released: Mutex::new(HashSet::new()),
            });
            let accept = {
                let state = Arc::clone(&state);
                tokio::spawn(async move {
                    loop {
                        let Ok((socket, _)) = listener.accept().await else {
                            break;
                        };
                        let state = Arc::clone(&state);
                        tokio::spawn(handle_conn(socket, state));
                    }
                })
            };
            StubServer {
                url: format!("http://{addr}"),
                state,
                _accept: accept,
            }
        }

        fn started_count(&self) -> usize {
            self.state.started.lock().len()
        }

        fn started_paths(&self) -> Vec<String> {
            self.state.started.lock().iter().cloned().collect()
        }

        fn release(&self, path: &str) {
            self.state.released.lock().insert(path.to_owned());
        }

        fn release_all(&self) {
            self.state.released.lock().insert("*".to_owned());
        }
    }

    async fn handle_conn(mut socket: TcpStream, state: Arc<StubState>) {
        let mut buf = Vec::with_capacity(2048);
        loop {
            let mut chunk = [0u8; 2048];
            match socket.read(&mut chunk).await {
                Ok(0) | Err(_) => return,
                Ok(n) => {
                    buf.extend_from_slice(&chunk[..n]);
                    if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                        break;
                    }
                    if buf.len() > 64 * 1024 {
                        return;
                    }
                }
            }
        }
        let text = String::from_utf8_lossy(&buf);
        let mut lines = text.split("\r\n");
        let Some(request_line) = lines.next() else {
            return;
        };
        let Some(path) = request_line.split_whitespace().nth(1).map(str::to_owned) else {
            return;
        };
        let range_header = lines.find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.trim()
                .eq_ignore_ascii_case("range")
                .then(|| value.trim().trim_start_matches("bytes=").to_owned())
        });

        state.started.lock().insert(path.clone());

        let total = state.body.len() as u64;
        let range = range_header.and_then(|header| {
            let (start, end) = header.split_once('-')?;
            let start: u64 = start.trim().parse().ok()?;
            let end: u64 = end.trim().parse().unwrap_or(total - 1);
            Some((start, end.min(total - 1)))
        });
        let (slice, content_range) = match range {
            Some((start, end)) => (
                &state.body[start as usize..=end as usize],
                format!("bytes {start}-{end}/{total}"),
            ),
            None => (&state.body[..], format!("bytes 0-0/{total}")),
        };

        let headers = format!(
            "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: {content_range}\r\nAccept-Ranges: bytes\r\nConnection: close\r\n\r\n",
            slice.len()
        );
        if socket.write_all(headers.as_bytes()).await.is_err() {
            return;
        }

        let is_range_probe = range == Some((0, 0));
        if state.gated && !is_range_probe {
            loop {
                {
                    let released = state.released.lock();
                    if released.contains(&path) || released.contains("*") {
                        break;
                    }
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }

        let _ = socket.write_all(slice).await;
        let _ = socket.shutdown().await;
    }

    fn request(server: &StubServer, dir: &TempDir, name: &str) -> DownloadRequest {
        DownloadRequest::new(
            name.to_owned(),
            Url::parse(&format!("{}/{name}", server.url)).unwrap(),
            Utf8Path::new(dir.path().to_str().unwrap()).join(name),
        )
    }

    async fn wait_until(mut condition: impl FnMut() -> bool) {
        tokio::time::timeout(Duration::from_secs(10), async {
            while !condition() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("timed out waiting for condition");
    }

    async fn next_report(rx: &mut broadcast::Receiver<QueueReport>) -> QueueReport {
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                match rx.recv().await {
                    Ok(report) => break report,
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => {
                        panic!("queue report channel closed")
                    }
                }
            }
        })
        .await
        .expect("timed out waiting for queue report")
    }

    async fn wait_completed(rx: &mut broadcast::Receiver<QueueReport>, id: DownloadId) -> Download {
        loop {
            if let QueueReport::Completed(download) = next_report(rx).await
                && download.request.id == id
            {
                return download;
            }
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn enqueue_below_limit_starts_and_completes_immediately() {
        let body: Vec<u8> = (0..256 * 1024u32).map(|i| (i % 251) as u8).collect();
        let server = StubServer::start(body.clone(), false).await;
        let dir = tempdir().unwrap();
        let manager = Arc::new(DownloadManager::new(ManagerOptions::default()));
        let queue = DownloadQueue::new(&Handle::current(), manager, QueueOptions::default());
        let mut reports = queue.subscribe();

        let id = queue.enqueue(request(&server, &dir, "mod.zip")).unwrap();

        let download = wait_completed(&mut reports, id).await;
        assert_eq!(download.status, Status::Completed);
        assert_eq!(
            std::fs::read(download.request.dest.as_std_path()).unwrap(),
            body
        );
        assert!(!queue.cancel(id));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn enqueue_beyond_limit_caps_concurrency_at_three() {
        let server = StubServer::start(vec![7u8; 64 * 1024], true).await;
        let dir = tempdir().unwrap();
        let manager = Arc::new(DownloadManager::new(ManagerOptions::default()));
        let queue = DownloadQueue::new(&Handle::current(), manager, QueueOptions::default());
        let mut reports = queue.subscribe();

        let mut ids = Vec::new();
        for i in 0..5 {
            ids.push(
                queue
                    .enqueue(request(&server, &dir, &format!("job{i}")))
                    .unwrap(),
            );
        }

        wait_until(|| server.started_count() == 3).await;
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert_eq!(
            server.started_count(),
            3,
            "4th job started before a slot freed"
        );

        server.release_all();
        let mut remaining: HashSet<DownloadId> = ids.into_iter().collect();
        while !remaining.is_empty() {
            if let QueueReport::Completed(d) = next_report(&mut reports).await {
                assert_eq!(d.status, Status::Completed);
                remaining.remove(&d.request.id);
            }
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn enqueue_beyond_limit_starts_pending_in_fifo_order() {
        let server = StubServer::start(vec![7u8; 64 * 1024], true).await;
        let dir = tempdir().unwrap();
        let manager = Arc::new(DownloadManager::new(ManagerOptions::default()));
        let queue = DownloadQueue::new(&Handle::current(), manager, QueueOptions::default());
        let mut reports = queue.subscribe();

        let mut ids = Vec::new();
        for i in 0..5 {
            ids.push(
                queue
                    .enqueue(request(&server, &dir, &format!("job{i}")))
                    .unwrap(),
            );
        }

        wait_until(|| server.started_count() == 3).await;
        let mut first = server.started_paths();
        first.sort();
        assert_eq!(first, ["/job0", "/job1", "/job2"]);

        server.release("/job0");
        wait_until(|| server.started_count() == 4).await;
        let mut second = server.started_paths();
        second.sort();
        assert_eq!(second, ["/job0", "/job1", "/job2", "/job3"]);

        server.release_all();
        let mut remaining: HashSet<DownloadId> = ids.into_iter().collect();
        while !remaining.is_empty() {
            if let QueueReport::Completed(d) = next_report(&mut reports).await {
                remaining.remove(&d.request.id);
            }
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn progress_from_manager_is_forwarded() {
        let body: Vec<u8> = (0..2 * 1024 * 1024u32).map(|i| (i % 251) as u8).collect();
        let server = StubServer::start(body.clone(), false).await;
        let dir = tempdir().unwrap();
        let manager = Arc::new(DownloadManager::new(ManagerOptions::default()));
        let queue = DownloadQueue::new(&Handle::current(), manager, QueueOptions::default());
        let mut reports = queue.subscribe();

        let id = queue.enqueue(request(&server, &dir, "big.bin")).unwrap();

        let mut progress_reports = 0u32;
        let download = loop {
            match next_report(&mut reports).await {
                QueueReport::Progress(p) if p.id == id => {
                    assert!(p.received_bytes <= p.total_bytes);
                    progress_reports += 1;
                }
                QueueReport::Completed(d) if d.request.id == id => break d,
                _ => {}
            }
        };
        assert_eq!(download.status, Status::Completed);
        assert!(progress_reports > 0, "expected forwarded progress reports");
        assert_eq!(
            std::fs::read(download.request.dest.as_std_path()).unwrap(),
            body
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn cancel_queued_job_completes_as_cancelled_without_starting() {
        let server = StubServer::start(vec![1u8; 64 * 1024], true).await;
        let dir = tempdir().unwrap();
        let manager = Arc::new(DownloadManager::new(ManagerOptions::default()));
        let queue = DownloadQueue::new(
            &Handle::current(),
            manager,
            QueueOptions {
                max_parallel_jobs: 1,
                ..Default::default()
            },
        );
        let mut reports = queue.subscribe();

        let id_a = queue.enqueue(request(&server, &dir, "blocked")).unwrap();
        wait_until(|| server.started_count() == 1).await;
        let id_b = queue.enqueue(request(&server, &dir, "queued")).unwrap();

        assert!(queue.cancel(id_b));

        server.release_all();
        assert_eq!(
            wait_completed(&mut reports, id_a).await.status,
            Status::Completed
        );
        let b = wait_completed(&mut reports, id_b).await;
        assert_eq!(b.status, Status::Cancelled);
        assert!(
            !server.started_paths().contains(&"/queued".to_owned()),
            "cancelled queued job should never touch the network"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn cancel_running_job_cancels_the_download() {
        let server = StubServer::start(vec![1u8; 64 * 1024], true).await;
        let dir = tempdir().unwrap();
        let manager = Arc::new(DownloadManager::new(ManagerOptions::default()));
        let queue = DownloadQueue::new(&Handle::current(), manager, QueueOptions::default());
        let mut reports = queue.subscribe();

        let req = request(&server, &dir, "running");
        let dest = req.dest.clone();
        let id = queue.enqueue(req).unwrap();

        wait_until(|| server.started_count() == 1).await;

        assert!(queue.cancel(id));
        let download = wait_completed(&mut reports, id).await;
        assert_eq!(download.status, Status::Cancelled);
        assert!(!dest.exists(), "manager deletes partial files");

        server.release_all();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn cancel_unknown_id_returns_false() {
        let manager = Arc::new(DownloadManager::new(ManagerOptions::default()));
        let queue = DownloadQueue::new(&Handle::current(), manager, QueueOptions::default());
        assert!(!queue.cancel(DownloadId::new()));
    }
}
