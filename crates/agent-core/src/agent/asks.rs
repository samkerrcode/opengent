//! Questions a running tool call puts to the user while it keeps running (today: whether a
//! command may reach a host its allowed domains don't cover). The tool host asks through
//! [`RunAsks`]; the run's loop, which owns the [`AskInbox`], announces each question as a
//! run event tagged with the call that asked, and passes the answer back
//! (`RunCoordinator::resolve_ask`). A run nobody watches has no inbox: its questions get no
//! answer at once, and the asker applies its rules without one.

use tokio::sync::{mpsc, oneshot};

use crate::domain::ApprovalDecision;

/// What a tool call asks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Question {
    /// May the command reach `host` on `port`?
    Network { host: String, port: u16 },
}

/// One question on its way to the run's loop, with where to send the answer.
pub(crate) struct Ask {
    pub question: Question,
    pub reply: oneshot::Sender<ApprovalDecision>,
}

/// A run's line to its user, handed to tool hosts. Cheap to clone.
#[derive(Clone, Default)]
pub struct RunAsks {
    tx: Option<mpsc::UnboundedSender<Ask>>,
}

/// The run loop's end of [`RunAsks`].
pub struct AskInbox(pub(crate) mpsc::UnboundedReceiver<Ask>);

impl RunAsks {
    /// Nobody can answer (scheduled and piped runs): every question gets no answer.
    pub fn unattended() -> Self {
        Self { tx: None }
    }

    /// A run with someone watching; the inbox goes to the run (`RunRequest::asks`).
    pub fn interactive() -> (Self, AskInbox) {
        let (tx, rx) = mpsc::unbounded_channel();
        (Self { tx: Some(tx) }, AskInbox(rx))
    }

    /// Whether a question can be answered at all.
    pub fn can_ask(&self) -> bool {
        self.tx.as_ref().is_some_and(|tx| !tx.is_closed())
    }

    /// Asks and waits. `None`: nobody can answer, or the question closed unanswered (timed
    /// out, the call ended, the run stopped).
    pub async fn ask(&self, question: Question) -> Option<ApprovalDecision> {
        let tx = self.tx.as_ref()?;
        let (reply, answer) = oneshot::channel();
        tx.send(Ask { question, reply }).ok()?;
        answer.await.ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn question() -> Question {
        Question::Network {
            host: "example.com".into(),
            port: 443,
        }
    }

    #[tokio::test]
    async fn unattended_runs_get_no_answer_at_once() {
        let asks = RunAsks::unattended();
        assert!(!asks.can_ask());
        assert_eq!(asks.ask(question()).await, None);
        assert_eq!(RunAsks::default().ask(question()).await, None);
    }

    #[tokio::test]
    async fn an_answer_reaches_the_asker_and_a_dropped_one_is_none() {
        let (asks, mut inbox) = RunAsks::interactive();
        assert!(asks.can_ask());
        let asker = tokio::spawn({
            let asks = asks.clone();
            async move { asks.ask(question()).await }
        });
        let ask = inbox.0.recv().await.unwrap();
        assert_eq!(ask.question, question());
        ask.reply.send(ApprovalDecision::AllowOnce).unwrap();
        assert_eq!(asker.await.unwrap(), Some(ApprovalDecision::AllowOnce));

        let asker = tokio::spawn({
            let asks = asks.clone();
            async move { asks.ask(question()).await }
        });
        drop(inbox.0.recv().await.unwrap());
        assert_eq!(asker.await.unwrap(), None);

        drop(inbox);
        assert!(!asks.can_ask());
        assert_eq!(asks.ask(question()).await, None);
    }
}
