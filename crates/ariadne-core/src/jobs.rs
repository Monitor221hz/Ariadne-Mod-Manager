use ariadne_nexus::sso::SsoOutcome;
use tokio::sync::mpsc;

#[derive(Debug, Clone)]
pub enum TaskCompletion {
    Login(SsoOutcome),
}

pub type TaskSender = mpsc::Sender<TaskCompletion>;
pub type TaskReceiver = mpsc::Receiver<TaskCompletion>;
