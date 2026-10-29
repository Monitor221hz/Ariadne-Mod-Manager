// owns all state, mutates only through execute!

use std::collections::VecDeque;
use std::sync::Arc;

use crate::command::{Command, Outcome};
use crate::event::{Event, Snapshot};

const HISTORY_CAP: usize = 100;

#[derive(Debug, Clone, PartialEq, Default)]
struct State {
    revision: u64,
}

pub struct ModManager {
    state: Arc<State>,
    undo: VecDeque<Arc<State>>,
    redo: VecDeque<Arc<State>>,
}

impl ModManager {
    pub fn new() -> Self {
        Self {
            state: Arc::new(State::default()),
            undo: VecDeque::new(),
            redo: VecDeque::new(),
        }
    }

    pub async fn execute(&mut self, command: Command) -> (Outcome, Vec<Event>) {
        match command {
            Command::Ping => (Outcome::Pong, vec![]),

            Command::Shutdown => (Outcome::Accepted, vec![]),
            Command::Undo => self.undo(),
            Command::Redo => self.redo(),
            Command::Reconcile => (Outcome::Accepted, self.reconcile()),
            //   let state = self.begin_model_mutation();
            //   ...mutate state stuff...
            //   vec![...fine-grained events...]
        }
    }

    pub fn snapshot(&self) -> Snapshot {
        Snapshot::default()
    }

    pub(crate) fn begin_model_mutation(&mut self) -> &mut State {
        self.undo.push_back(self.state.clone());
        if self.undo.len() > HISTORY_CAP {
            self.undo.pop_front();
        }
        self.redo.clear();
        Arc::make_mut(&mut self.state)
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

impl Default for ModManager {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn ping_produces_pong_receipt_without_events() {
        let mut core = ModManager::new();
        let (outcome, events) = core.execute(Command::Ping).await;
        assert_eq!(outcome, Outcome::Pong);
        assert_eq!(events, vec![]);
    }

    #[tokio::test]
    async fn shutdown_produces_no_events() {
        let mut core = ModManager::new();
        let (outcome, events) = core.execute(Command::Shutdown).await;
        assert_eq!(outcome, Outcome::Accepted);
        assert_eq!(events, vec![]);
    }

    #[tokio::test]
    async fn snapshot_is_default_initially() {
        let core = ModManager::new();
        assert_eq!(core.snapshot(), Snapshot::default());
    }

    #[tokio::test]
    async fn undo_restores_pre_mutation_state() {
        let mut core = ModManager::new();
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
        let mut core = ModManager::new();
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
        let mut core = ModManager::new();
        core.begin_model_mutation().revision = 1;
        core.execute(Command::Undo).await;

        core.begin_model_mutation().revision = 5;
        let (outcome, _) = core.execute(Command::Redo).await;
        assert_eq!(outcome, Outcome::NothingToRedo);
    }

    #[tokio::test]
    async fn undo_and_redo_emit_snapshot_then_reconcile_events() {
        let mut core = ModManager::new();
        core.begin_model_mutation().revision = 1;
        core.begin_model_mutation().revision = 2;

        let (_, events) = core.execute(Command::Undo).await;
        assert!(matches!(events.as_slice(), [Event::Snapshot(_), ..]));

        let (_, events) = core.execute(Command::Redo).await;
        assert!(matches!(events.as_slice(), [Event::Snapshot(_), ..]));
    }

    #[tokio::test]
    async fn explicit_reconcile_is_a_no_op_when_world_agrees() {
        let mut core = ModManager::new();

        let (outcome, events) = core.execute(Command::Reconcile).await;
        assert_eq!(outcome, Outcome::Accepted);
        assert_eq!(events, vec![]);
    }
}
