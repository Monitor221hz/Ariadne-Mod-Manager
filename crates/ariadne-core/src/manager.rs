// owns all state, mutates only through execute!

use std::collections::VecDeque;

use std::env;
use std::str::FromStr;

use ariadne_downloads::manager::{DownloadManager, ManagerOptions};
use ariadne_downloads::queue::{DownloadQueue, QueueOptions};

use ariadne_games::catalog::GameCatalog;
use ariadne_nexus::NexusError;
use ariadne_nexus::registration::NxmRegistration;
use ariadne_protocol::link::nxm::NxmLink;

use camino::Utf8PathBuf;
use indexmap::IndexMap;
use tokio::runtime::Handle;
use tokio::task;

use crate::command::{Command, Outcome};
use crate::db::BlobDatabase;
use crate::dirs;
use crate::event::{
    AccountSnapshot, DetectedGame, Event, InstancesEvent, InstancesSnapshot, Snapshot,
};
use crate::jobs::{TaskCompletion, TaskSender};

use self::login::{LoginManager, NexusLoginState};
use self::mods::InstanceManager;

pub mod login;
pub mod mods;

const HISTORY_CAP: usize = 100;

#[derive(Debug, Clone, PartialEq, Default)]
pub struct State {
    revision: u64,
    pub nexus_login: NexusLoginState,
}

pub struct ModManager {
    state: State,
    undo: VecDeque<State>,
    redo: VecDeque<State>,
    login: LoginManager,
    downloads: DownloadQueue,
    tasks: TaskSender,
    db: BlobDatabase,
    catalog: GameCatalog,
    detected: Vec<DetectedGame>,
    instances: InstanceManager,
}

impl ModManager {
    pub fn new(report_tx: TaskSender) -> Self {
        let dir = dirs::default_state_dir().unwrap();
        std::fs::create_dir_all(&dir).unwrap();
        let db = BlobDatabase::create(dir.join("ariadne.redb")).unwrap_or_else(|err| {
            eprintln!("failed to open ariadne.redb ({err}); running without persistence");
            BlobDatabase::in_memory()
        });
        let mut instance_manager = InstanceManager::default();
        if let Ok(instances) = db.list_instances() {
            for instance in instances {
                instance_manager
                    .instances
                    .insert(instance.name.to_string(), instance);
            }
        }
        if let Ok(Some(active_instance)) = db.get_active_instance() {
            instance_manager.active_instance = active_instance;
        }
        Self::with_storage(report_tx, LoginManager::new(), db, instance_manager)
    }

    pub(crate) fn with_login(report_tx: TaskSender, login: LoginManager) -> Self {
        Self::with_storage(
            report_tx,
            login,
            BlobDatabase::in_memory(),
            InstanceManager::default(),
        )
    }

    fn with_storage(
        report_tx: TaskSender,
        login: LoginManager,
        db: BlobDatabase,
        instances: InstanceManager,
    ) -> Self {
        let mut login = login;
        let state = State {
            revision: 0,
            nexus_login: login.nexus.initial_state(),
        };
        Self {
            state,
            undo: VecDeque::new(),
            redo: VecDeque::new(),
            login,
            downloads: DownloadQueue::new(
                &Handle::current(),
                DownloadManager::new(ManagerOptions::default()).into(),
                QueueOptions::default(),
            ),
            tasks: report_tx,
            db,
            catalog: GameCatalog::new(),
            detected: Vec::new(),
            instances,
        }
    }
    pub async fn execute(&mut self, command: Command) -> (Outcome, Vec<Event>) {
        match command {
            Command::Ping => (Outcome::Pong, vec![]),

            Command::Shutdown => (Outcome::Accepted, vec![]),
            Command::Undo => self.undo(),
            Command::Redo => self.redo(),
            Command::Reconcile => (Outcome::Accepted, self.reconcile()),
            Command::NexusLogin => {
                self.begin_model_mutation();
                let url = self.login.nexus.begin(self.tasks.clone());
                (Outcome::LoginPending(url), vec![])
            }
            Command::RegisterNxm => {
                let Ok(reg) = NxmRegistration::new() else {
                    return (Outcome::Failed("Could not register.".into()), vec![]);
                };
                let outcome = reg
                    .register()
                    .map_or_else(|d| Outcome::Failed(d.to_string()), |_| Outcome::Accepted);
                (outcome, vec![])
            }
            Command::UnregisterNxm => {
                let Ok(reg) = NxmRegistration::new() else {
                    return (Outcome::Failed("Could not unregister.".into()), vec![]);
                };
                let outcome = reg
                    .unregister()
                    .map_or_else(|d| Outcome::Failed(d.to_string()), |_| Outcome::Accepted);
                (outcome, vec![])
            }
            Command::DiagNxm => {
                let Ok(reg) = NxmRegistration::new() else {
                    return (
                        Outcome::Failed("Could not find registration.".into()),
                        vec![],
                    );
                };
                let outcome = Outcome::Report(reg.diagnostic_report());
                (outcome, vec![])
            }
            Command::LoadGameCatalog => {
                let Ok(Some(exe_path)) =
                    env::current_exe().and_then(|p| Ok(Utf8PathBuf::from_path_buf(p).ok()))
                else {
                    return (Outcome::Failed("failed to find exe".into()), vec![]);
                };
                let Some(exe_dir) = exe_path.parent() else {
                    return (Outcome::Failed("failed to find exe dir".into()), vec![]);
                };
                let dir = exe_dir.join("supported");
                let result = task::spawn_blocking(move || {
                    let mut catalog = GameCatalog::new();
                    catalog
                        .collect(&dir)
                        .map_err(|err| format!("{dir}: {err}"))
                        .map(|_| catalog)
                })
                .await;

                let catalog = match result {
                    Ok(Ok(catalog)) => catalog,
                    Ok(Err(msg)) => return (Outcome::Failed(msg), vec![]),
                    Err(_) => return (Outcome::Failed("catalog task panicked".into()), vec![]),
                };
                let count = catalog.steam_games().count() + catalog.gog_games().count();
                self.catalog = catalog;
                (Outcome::Report(format!("{count} supported games")), vec![])
            }
            Command::DetectGames => {
                let catalog = self.catalog.clone();
                let result = task::spawn_blocking(move || {
                    ariadne_games::location::steam::find_installed_games(catalog)
                })
                .await;
                let Ok(found) = result else {
                    return (Outcome::Failed("detect task panicked".into()), vec![]);
                };
                self.detected = found
                    .into_iter()
                    .filter_map(|game| {
                        let name = self.catalog.get(&game.vendor)?.name.clone();
                        Some(DetectedGame { name, game })
                    })
                    .collect();
                (Outcome::Accepted, vec![Event::Snapshot(self.snapshot())])
            }
            Command::AddInstance { name, vendor } => {
                let Some(detected) = self.detected.iter().find(|g| g.game.vendor == vendor) else {
                    return (Outcome::Failed("game was not detected".into()), vec![]);
                };
                if self.instances.instances.contains_key(&name) {
                    return (Outcome::Failed("instance already exists".into()), vec![]);
                }
                let instance = mods::Instance {
                    name: name.as_str().into(),
                    game: detected.game.clone(),
                    profiles: IndexMap::from([("Default".to_string(), mods::List::default())]),
                    active_profile: "Default".into(),
                };
                if let Err(err) = self.db.upsert_instance(&instance) {
                    return (Outcome::Failed(err.to_string()), vec![]);
                }
                if let Err(err) = self.db.set_active_instance(&name) {
                    return (Outcome::Failed(err.to_string()), vec![]);
                }
                self.instances.instances.insert(name.clone(), instance);
                self.instances.active_instance = name.clone();
                (
                    Outcome::Accepted,
                    vec![
                        Event::Instances(InstancesEvent::Added(name)),
                        Event::Snapshot(self.snapshot()),
                    ],
                )
            }
            Command::SelectInstance { name } => {
                if !self.instances.instances.contains_key(&name) {
                    return (Outcome::Failed("unknown instance".into()), vec![]);
                }
                self.instances.active_instance = name.clone();
                if let Err(err) = self.db.set_active_instance(&name) {
                    return (Outcome::Failed(err.to_string()), vec![]);
                }
                (
                    Outcome::Accepted,
                    vec![
                        Event::Instances(InstancesEvent::Activated(name)),
                        Event::Snapshot(self.snapshot()),
                    ],
                )
            }
            Command::Download { source } => {
                let Ok(nxm) = NxmLink::from_str(&source) else {
                    return (Outcome::Failed("Could not parse nxm.".into()), vec![]);
                };
                let NxmLink::Mod { .. } = nxm else {
                    return (
                        Outcome::Failed("Collections are not supported yet.".into()),
                        vec![],
                    );
                };

                todo!()
            } //   let state = self.begin_model_mutation();
              //   ...mutate state stuff...
              //   vec![...fine-grained events...]
        }
    }

    pub async fn ensure_validated(&mut self) -> Result<Vec<Event>, NexusError> {
        let effect = self
            .login
            .nexus
            .ensure_validated(&self.state.nexus_login)
            .await?;
        if let Some(state) = effect.state {
            self.state.nexus_login = state;
        }
        Ok(effect.events)
    }

    pub async fn handle_task_completion(&mut self, completion: TaskCompletion) -> Vec<Event> {
        match completion {
            TaskCompletion::Login(outcome) => {
                let effect = self.login.nexus.finish(outcome).await;
                if let Some(state) = effect.state {
                    self.state.nexus_login = state;
                }
                effect.events
            }
        }
    }

    pub fn snapshot(&self) -> Snapshot {
        let mut snapshot = Snapshot::default();
        snapshot.account = AccountSnapshot {
            nexus: self.state.nexus_login.clone(),
        };
        snapshot.instances = InstancesSnapshot {
            names: self.instances.instances.keys().cloned().collect(),
            active: (!self.instances.active_instance.is_empty())
                .then(|| self.instances.active_instance.clone()),
            detected: self.detected.clone(),
        };
        snapshot
    }

    pub(crate) fn begin_model_mutation(&mut self) -> &mut State {
        self.undo.push_back(self.state.clone());
        if self.undo.len() > HISTORY_CAP {
            self.undo.pop_front();
        }
        self.redo.clear();
        &mut self.state
    }
    // ALWAYS BE idempotent, offline, free
    fn reconcile(&mut self) -> Vec<Event> {
        vec![]
    }

    fn undo(&mut self) -> (Outcome, Vec<Event>) {
        match self.undo.pop_back() {
            Some(state) => {
                self.redo
                    .push_back(std::mem::replace(&mut self.state, state));
                let mut events = vec![Event::Snapshot(self.snapshot())];
                events.extend(self.reconcile());
                (Outcome::Undone, events)
            }
            None => (Outcome::NothingToUndo, vec![]),
        }
    }

    fn redo(&mut self) -> (Outcome, Vec<Event>) {
        match self.redo.pop_back() {
            Some(state) => {
                self.undo
                    .push_back(std::mem::replace(&mut self.state, state));
                let mut events = vec![Event::Snapshot(self.snapshot())];
                events.extend(self.reconcile());
                (Outcome::Redone, events)
            }
            None => (Outcome::NothingToRedo, vec![]),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ariadne_nexus::sso::SsoOutcome;

    fn core() -> ModManager {
        crate::testutil::mock_keyring();
        let (tx, _rx) = tokio::sync::mpsc::channel::<TaskCompletion>(64);
        ModManager::new(tx)
    }

    #[tokio::test]
    async fn ping_produces_pong_receipt_without_events() {
        let mut core = core();
        let (outcome, events) = core.execute(Command::Ping).await;
        assert_eq!(outcome, Outcome::Pong);
        assert_eq!(events, vec![]);
    }

    #[tokio::test]
    async fn shutdown_produces_no_events() {
        let mut core = core();
        let (outcome, events) = core.execute(Command::Shutdown).await;
        assert_eq!(outcome, Outcome::Accepted);
        assert_eq!(events, vec![]);
    }

    #[tokio::test]
    async fn snapshot_is_default_initially() {
        let core = core();
        let mut expected = Snapshot::default();
        expected.account.nexus = core.state.nexus_login.clone();
        assert_eq!(core.snapshot(), expected);
    }

    #[tokio::test]
    async fn undo_restores_pre_mutation_state() {
        let mut core = core();
        core.begin_model_mutation().revision = 1;
        core.begin_model_mutation().revision = 2;

        let (outcome, events) = core.execute(Command::Undo).await;
        assert_eq!(outcome, Outcome::Undone);
        assert!(matches!(events.as_slice(), [Event::Snapshot(_), ..]));
        assert_eq!(core.state.revision, 1);

        core.execute(Command::Undo).await;
        assert_eq!(core.state.revision, 0);

        let (outcome, events) = core.execute(Command::Undo).await;
        assert_eq!(outcome, Outcome::NothingToUndo);
        assert_eq!(events, vec![]);
        assert_eq!(core.state.revision, 0);
    }

    #[tokio::test]
    async fn redo_replays_undone_mutations() {
        let mut core = core();
        core.begin_model_mutation().revision = 1;
        core.begin_model_mutation().revision = 2;
        core.execute(Command::Undo).await;
        core.execute(Command::Undo).await;

        let (outcome, _) = core.execute(Command::Redo).await;
        assert_eq!(outcome, Outcome::Redone);
        assert_eq!(core.state.revision, 1);
        core.execute(Command::Redo).await;
        assert_eq!(core.state.revision, 2);

        let (outcome, events) = core.execute(Command::Redo).await;
        assert_eq!(outcome, Outcome::NothingToRedo);
        assert_eq!(events, vec![]);
    }

    #[tokio::test]
    async fn new_mutation_clears_redo() {
        let mut core = core();
        core.begin_model_mutation().revision = 1;
        core.execute(Command::Undo).await;

        core.begin_model_mutation().revision = 5;
        let (outcome, _) = core.execute(Command::Redo).await;
        assert_eq!(outcome, Outcome::NothingToRedo);
    }

    #[tokio::test]
    async fn undo_and_redo_emit_snapshot_then_reconcile_events() {
        let mut core = core();
        core.begin_model_mutation().revision = 1;
        core.begin_model_mutation().revision = 2;

        let (_, events) = core.execute(Command::Undo).await;
        assert!(matches!(events.as_slice(), [Event::Snapshot(_), ..]));

        let (_, events) = core.execute(Command::Redo).await;
        assert!(matches!(events.as_slice(), [Event::Snapshot(_), ..]));
    }

    #[tokio::test]
    async fn explicit_reconcile_is_a_no_op_when_world_agrees() {
        let mut core = core();

        let (outcome, events) = core.execute(Command::Reconcile).await;
        assert_eq!(outcome, Outcome::Accepted);
        assert_eq!(events, vec![]);
    }

    #[tokio::test]
    async fn handle_task_completion_login_failed_leaves_state_untouched() {
        let mut core = core();
        let before = core.state.nexus_login.clone();

        let events = core
            .handle_task_completion(TaskCompletion::Login(SsoOutcome::Failed("rejected".into())))
            .await;

        assert_eq!(core.state.nexus_login, before);
        assert!(matches!(
            events.as_slice(),
            [Event::Account(crate::event::AccountEvent::FailedAuth(_))]
        ));
    }
}
