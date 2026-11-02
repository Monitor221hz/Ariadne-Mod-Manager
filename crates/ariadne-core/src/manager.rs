// owns all state, mutates only through execute!

use std::collections::VecDeque;

use std::str::FromStr;

use ariadne_downloads::manager::{DownloadManager, ManagerOptions};
use ariadne_downloads::queue::{DownloadQueue, QueueOptions};

use ariadne_nexus::NexusError;
use ariadne_nexus::registration::NxmRegistration;
use ariadne_protocol::link::nxm::NxmLink;

use tokio::runtime::Handle;

use crate::command::{Command, Outcome};
use crate::event::{AccountSnapshot, Event, Snapshot};
use crate::jobs::{TaskCompletion, TaskSender};

use self::login::{LoginManager, NexusLoginState};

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
}

impl ModManager {
    pub fn new(report_tx: TaskSender) -> Self {
        Self::with_login(report_tx, LoginManager::new())
    }

    pub(crate) fn with_login(report_tx: TaskSender, login: LoginManager) -> Self {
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
        //   to-do: undeploy  extra links/copies; relink or copy missing,trash orphaned installed files, reextract missing ones from archive if exist,
        //   trash orphaned archives, if archives purged from trash or simply absent then report event with a suggested re-download command
        //   cancel any in-flight job absent from the restored state's job registry, etc.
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
