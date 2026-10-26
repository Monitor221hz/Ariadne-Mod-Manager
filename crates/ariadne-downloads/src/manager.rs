use std::time::{Duration, SystemTime};

use camino::Utf8Path;
use fast_down::{
    Event, FileId, Merge, ProgressEntry, Proxy, Total,
    fast_puller::{FastDownPuller, FastDownPullerOptions},
    multi::{DownloadOptions, download_multi},
};
use reqwest::{Client, header::HeaderMap};
use tokio::{fs, io::AsyncReadExt, sync::watch};
use tokio_util::sync::CancellationToken;

use crate::types::{
    Checksum, Download, DownloadProgress, DownloadRequest,
    Status::{self, Running},
};

#[derive(Debug, Clone)]
pub struct ManagerOptions {
    pub concurrent: usize,

    pub max_retries: usize,

    pub retry_gap: Duration,

    pub pull_timeout: Duration,

    pub min_chunk_size: u64,

    pub push_queue_cap: usize,

    pub max_speculative: usize,
}

impl Default for ManagerOptions {
    fn default() -> Self {
        Self {
            concurrent: 8,
            max_retries: 3,
            retry_gap: Duration::from_secs(1),
            pull_timeout: Duration::from_secs(30),
            min_chunk_size: 1 << 20, // 1 MiB
            push_queue_cap: 1024,
            max_speculative: 3,
        }
    }
}

pub struct DownloadManager {
    client: Client,
    options: ManagerOptions,
}

impl DownloadManager {
    pub fn new(options: ManagerOptions) -> Self {
        Self {
            client: Client::new(),
            options,
        }
    }

    pub async fn download(
        &self,
        request: DownloadRequest,
        cancel: CancellationToken,
        progress: &watch::Sender<DownloadProgress>,
    ) -> Download {
        let total = self.fetch_total_size(&request.source).await.unwrap_or(0);
        let mut download = Download {
            request,
            received_bytes: 0,
            total_bytes: total,
            bps: 0.0,
            started: SystemTime::now(),
            finished: None,
            status: Running,
        };
        let _ = progress.send(download.progress());
        if let Some(dir) = download.request.dest.parent()
            && fs::create_dir_all(dir).await.is_err()
        {
            download.status = Status::Failed;
            return download;
        }
        let Ok(file) = fs::File::create(&download.request.dest).await else {
            download.status = Status::Failed;
            return download;
        };
        let Ok(pusher) = fast_down::StdFilePusher::new(file, total, false).await else {
            download.status = Status::Failed;
            return download;
        };
        let Ok(puller) = FastDownPuller::new(FastDownPullerOptions {
            url: download.request.source.clone(),
            headers: HeaderMap::new().into(),
            proxy: Proxy::No,
            accept_invalid_certs: false,
            accept_invalid_hostnames: false,
            cookie_store: false,
            file_id: FileId::default(),
            resp: None,
            available_ips: Vec::new().into(),
            max_redirects: 10,
        }) else {
            download.status = Status::Failed;
            return download;
        };
        let session = if total == 0 {
            SessionOptions::Single(fast_down::single::DownloadOptions {
                retry_gap: self.options.retry_gap,
                push_queue_cap: self.options.push_queue_cap,
            })
        } else {
            SessionOptions::Multi(DownloadOptions {
                download_chunks: std::iter::once(0..total),
                concurrent: self.options.concurrent,
                retry_gap: self.options.retry_gap,
                pull_timeout: self.options.pull_timeout,
                push_queue_cap: self.options.push_queue_cap,
                min_chunk_size: self.options.min_chunk_size,
                max_speculative: self.options.max_speculative,
            })
        };
        download.status = match run_session(
            puller,
            pusher,
            session,
            cancel,
            self.options.max_retries,
            |b| {
                download.received_bytes = b;
                download.bps = download.received_bytes as f64
                    / download.started.elapsed().unwrap_or_default().as_secs_f64();
                let _ = progress.send(download.progress());
            },
        )
        .await
        {
            SessionOutcome::Completed => {
                if let Some(checksum) = &download.request.checksum {
                    if let Ok(valid) = verify_checksum(&download.request.dest, checksum).await {
                        if !valid {
                            Status::IntegrityMismatch
                        } else {
                            Status::Completed
                        }
                    } else {
                        Status::Failed
                    }
                } else {
                    Status::Completed
                }
            }
            SessionOutcome::Cancelled => Status::Cancelled,
            SessionOutcome::Failed(msg) => {
                dbg!(msg);
                Status::Failed
            }
        };
        download.finished = Some(SystemTime::now());
        let _ = progress.send(download.progress());
        if download.status != Status::Completed {
            let _ = fs::remove_file(&download.request.dest).await; // best attempt
            return download;
        }
        download
    }

    async fn fetch_total_size(&self, url: &reqwest::Url) -> Option<u64> {
        let response = self.client.head(url.clone()).send().await.ok()?;
        // parse directly cuz reqwest's `content_length()` reads the body's size hint and HEAD'sbody is 0
        response
            .headers()
            .get(reqwest::header::CONTENT_LENGTH)?
            .to_str()
            .ok()?
            .parse()
            .ok()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionOutcome {
    Completed,

    Cancelled,

    Failed(String),
}

enum SessionOptions<I: Iterator<Item = ProgressEntry>> {
    Multi(DownloadOptions<I>),
    Single(fast_down::single::DownloadOptions),
}

// CRITICAL: fast-down retries failed pulls FOREVER there is NO retry cap and so it must be enforced here or Nexus will ban my sorry ass
async fn run_session<R, W, I>(
    puller: R,
    pusher: W,
    session: SessionOptions<I>,
    cancel: CancellationToken,
    max_retries: usize,
    on_progress: impl FnMut(u64),
) -> SessionOutcome
where
    R: fast_down::Puller,
    W: fast_down::Pusher,
    I: Iterator<Item = ProgressEntry>,
{
    let result = match session {
        SessionOptions::Multi(options) => download_multi(puller, pusher, options),
        SessionOptions::Single(options) => {
            fast_down::single::download_single(puller, pusher, options)
        }
    };
    let mut merged: Vec<ProgressEntry> = Vec::new();
    let mut errors = 0;
    let mut last_error = String::new();
    let mut on_progress = on_progress;

    loop {
        tokio::select! {
            _ = cancel.cancelled() => { result.abort(); },
            event = result.recv() => match event {
                Err(_) => { break; },
                Ok(Event::PushProgress(range)) => {
                    merged.merge_progress(range);
                    on_progress(merged.total());
                }
                Ok(Event::PullError(_, e)) => {
                    errors += 1;
                    last_error = e.to_string();
                    if errors >= max_retries {
                        result.abort();
                    }
                }
                Ok(Event::PushError(_, _, e)) | Ok(Event::FlushError(e)) => {
                    errors += 1;
                    last_error = e.to_string();
                    if errors >= max_retries {
                        result.abort();
                    }
                }
                _ => {}
            }
        }
    }
    if cancel.is_cancelled() {
        SessionOutcome::Cancelled
    } else if errors >= max_retries {
        SessionOutcome::Failed(last_error)
    } else {
        SessionOutcome::Completed
    }
}

async fn verify_checksum(path: &Utf8Path, checksum: &Checksum) -> std::io::Result<bool> {
    let mut hasher = checksum.digest();
    let mut file = fs::File::open(path).await?;

    let mut buf = vec![0u8; 1 << 20];
    loop {
        match file.read(&mut buf).await {
            Ok(0) => break,
            Ok(n) => hasher.update(&buf[..n]),
            Err(e) => return Err(e),
        }
    }
    Ok(hasher.finalize_reset().as_ref() == checksum.expected)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::HashAlgorithm;
    use bytes::Bytes;
    use fast_down::{MemPusher, PullResult, PullerError, mock};
    use futures::stream;
    use md5::Digest as _;
    use std::sync::Arc;
    use std::time::Duration;
    use tempfile::tempdir;

    #[derive(Debug)]
    struct TestError;
    impl std::fmt::Display for TestError {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("test pull error")
        }
    }
    impl std::error::Error for TestError {}
    impl PullerError for TestError {}

    #[derive(Clone)]
    struct FailAlwaysPuller;
    impl fast_down::Puller for FailAlwaysPuller {
        type Error = TestError;
        fn pull(
            &mut self,
            _range: Option<&ProgressEntry>,
        ) -> impl std::future::Future<
            Output = PullResult<impl fast_down::PullStream<Self::Error>, Self::Error>,
        > + Send {
            let items: Vec<PullResult<Bytes, TestError>> =
                vec![Err((TestError, Some(Duration::ZERO)))];
            std::future::ready(Ok(stream::iter(items)))
        }
    }

    #[derive(Clone)]
    struct SlowPuller {
        data: Arc<[u8]>,
        delay: Duration,
    }
    impl fast_down::Puller for SlowPuller {
        type Error = TestError;
        fn pull(
            &mut self,
            range: Option<&ProgressEntry>,
        ) -> impl std::future::Future<
            Output = PullResult<impl fast_down::PullStream<Self::Error>, Self::Error>,
        > + Send {
            let bytes: Vec<u8> = match range {
                Some(r) => self.data[r.start as usize..r.end as usize].to_vec(),
                None => self.data.to_vec(),
            };
            let delay = self.delay;
            async move {
                tokio::time::sleep(delay).await;
                let items: Vec<PullResult<Bytes, TestError>> = vec![Ok(Bytes::from(bytes))];
                Ok(stream::iter(items))
            }
        }
    }

    fn test_options(len: u64) -> SessionOptions<impl Iterator<Item = ProgressEntry>> {
        SessionOptions::Multi(DownloadOptions {
            download_chunks: std::iter::once(0..len),
            concurrent: 4,
            retry_gap: Duration::from_millis(10),
            pull_timeout: Duration::from_secs(1),
            push_queue_cap: 64,
            min_chunk_size: 1,
            max_speculative: 2,
        })
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn session_completes_and_reports_total_progress() {
        let data = mock::build_mock_data(32 * 1024);
        let puller = mock::MockPuller::new(&data);
        let pusher = MemPusher::with_capacity(data.len());
        let receive = pusher.receive.clone();

        let mut last_progress = 0;
        let outcome = run_session(
            puller,
            pusher,
            test_options(data.len() as u64),
            CancellationToken::new(),
            3,
            |bytes| last_progress = bytes,
        )
        .await;

        assert_eq!(outcome, SessionOutcome::Completed);
        assert_eq!(last_progress, data.len() as u64);
        assert_eq!(&**receive.lock(), &*data);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn session_aborts_after_retry_cap() {
        let outcome = run_session(
            FailAlwaysPuller,
            MemPusher::with_capacity(1024),
            test_options(1024),
            CancellationToken::new(),
            3,
            |_| {},
        )
        .await;

        assert!(
            matches!(outcome, SessionOutcome::Failed(ref msg) if !msg.is_empty()),
            "expected Failed with the last error message, got {outcome:?}"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn session_cancelled_via_token() {
        let data: Arc<[u8]> = Arc::from(vec![b'x'; 1024].into_boxed_slice());
        let cancel = CancellationToken::new();
        let canceller = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            canceller.cancel();
        });

        let outcome = run_session(
            SlowPuller {
                data,
                delay: Duration::from_secs(30),
            },
            MemPusher::with_capacity(1024),
            test_options(1024),
            cancel,
            3,
            |_| {},
        )
        .await;

        assert_eq!(outcome, SessionOutcome::Cancelled);
    }

    #[tokio::test]
    async fn checksum_accepts_matching_and_rejects_mismatching() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("archive.bin");
        let contents = b"the quick brown fox";
        std::fs::write(&path, contents).unwrap();
        let path = Utf8Path::new(path.to_str().unwrap());

        let md5_hex = hex::encode(md5::Md5::digest(contents));
        let good = Checksum::new(&md5_hex, HashAlgorithm::Md5).unwrap();
        assert!(verify_checksum(path, &good).await.unwrap());

        let sha_hex = hex::encode(sha2::Sha256::digest(contents));
        let good_sha = Checksum::new(&sha_hex, HashAlgorithm::Sha256).unwrap();
        assert!(verify_checksum(path, &good_sha).await.unwrap());

        let wrong = Checksum::new(&"00".repeat(16), HashAlgorithm::Md5).unwrap();
        assert!(!verify_checksum(path, &wrong).await.unwrap());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn download_end_to_end_completes_with_file_on_disk() {
        let body: Vec<u8> = (0..4 * 1024 * 1024u32).map(|i| (i % 251) as u8).collect();

        let mut server = mockito::Server::new_async().await;

        let _head = server
            .mock("HEAD", "/archive.bin")
            .with_status(200)
            .with_header("content-length", &(body.len().to_string()))
            .create_async()
            .await;
        // (206) like a real CDN.
        let mock_body = body.clone();
        let _get = server
            .mock("GET", "/archive.bin")
            .with_status(206)
            .with_header("Accept-Ranges", "bytes")
            .with_body_from_request(move |request| {
                if !request.has_header("Range") {
                    return mock_body.clone();
                }
                let range = request.header("Range")[0].to_str().unwrap().to_owned();
                let span = range.rsplit('=').next().unwrap();
                let mut parts = span.splitn(2, '-');
                let start: usize = parts.next().unwrap().parse().unwrap();
                let end: usize = parts.next().unwrap().parse().unwrap();
                mock_body[start..=end].to_vec()
            })
            .create_async()
            .await;

        let dir = tempdir().unwrap();
        let dest = Utf8Path::new(dir.path().to_str().unwrap()).join("archive.bin");
        let request = DownloadRequest::new(
            "archive.bin".into(),
            reqwest::Url::parse(&format!("{}/archive.bin", server.url())).unwrap(),
            dest.clone(),
        );

        let manager = DownloadManager::new(ManagerOptions::default());
        let (progress_tx, _progress_rx) = watch::channel(Download::new(request.clone()).progress());

        let download = manager
            .download(request, CancellationToken::new(), &progress_tx)
            .await;

        assert_eq!(download.status, Status::Completed);
        assert_eq!(std::fs::read(dest.as_std_path()).unwrap(), body);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn download_with_unknown_size_falls_back_to_single_stream() {
        let body: Vec<u8> = (0..64 * 1024u32).map(|i| (i % 251) as u8).collect();

        let mut server = mockito::Server::new_async().await;

        let _get = server
            .mock("GET", "/archive.bin")
            .with_status(200)
            .with_body(&body)
            .create_async()
            .await;

        let dir = tempdir().unwrap();
        let dest = Utf8Path::new(dir.path().to_str().unwrap()).join("archive.bin");
        let request = DownloadRequest::new(
            "archive.bin".into(),
            reqwest::Url::parse(&format!("{}/archive.bin", server.url())).unwrap(),
            dest.clone(),
        );

        let manager = DownloadManager::new(ManagerOptions::default());
        let (progress_tx, _progress_rx) = watch::channel(Download::new(request.clone()).progress());

        let download = manager
            .download(request, CancellationToken::new(), &progress_tx)
            .await;

        assert_eq!(download.status, Status::Completed);
        assert_eq!(std::fs::read(dest.as_std_path()).unwrap(), body);
    }
}
