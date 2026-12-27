//! Idle actors belong to one coordinator. Its existing wake admission remains the
//! sole authority for starting a turn, whether the session is warm or cold.
use super::*;
use session::{SessionInitResult, SessionThread};
use std::collections::VecDeque;
use tokio_util::task::AbortOnDropHandle;

#[derive(Clone)]
pub(crate) struct IdleSessions {
    limit: usize,
    pool: Arc<parking_lot::Mutex<Pool>>,
}

#[derive(Default)]
struct Pool {
    idle: VecDeque<Idle>,
    // Never open a second persistence writer while the old actor is exiting.
    closing: HashMap<String, SessionThread>,
}

struct Idle {
    init: SessionInitResult,
    thread: SessionThread,
    parent: mpsc::UnboundedSender<SessionCommand>,
    policy: serde_json::Value,
    _watch: AbortOnDropHandle<()>,
}

impl Idle {
    fn id(&self) -> &str {
        self.init.handle.info.id.0.as_ref()
    }

    fn shutdown(&self) {
        let _ = self
            .init
            .handle
            .cmd_tx
            .send(SessionCommand::Shutdown(session::ShutdownKind::Graceful));
    }
}

impl Drop for Pool {
    fn drop(&mut self) {
        for child in &self.idle {
            child.shutdown();
        }
    }
}

impl Pool {
    fn evict(&mut self, index: usize) {
        if let Some(child) = self.idle.remove(index) {
            child.shutdown();
            self.closing.insert(child.id().to_owned(), child.thread);
        }
    }
}

impl IdleSessions {
    pub(super) fn new(limit: usize) -> Self {
        Self {
            limit,
            pool: Default::default(),
        }
    }

    pub(super) fn enabled(&self) -> bool {
        self.limit > 0
    }

    pub(super) fn release(&self, id: &str) {
        let mut pool = self.pool.lock();
        if let Some(index) = pool.idle.iter().position(|child| child.id() == id) {
            pool.evict(index);
        }
    }

    pub(super) fn park(
        &self,
        init: SessionInitResult,
        thread: SessionThread,
        parent: mpsc::UnboundedSender<SessionCommand>,
        policy: serde_json::Value,
    ) {
        let mut pool = self.pool.lock();
        pool.closing.retain(|_, thread| !thread.is_finished());
        if pool.idle.len() >= self.limit {
            pool.evict(0);
        }
        let weak = Arc::downgrade(&self.pool);
        let commands = init.handle.cmd_tx.clone();
        let parent_tx = parent.clone();
        // The child itself holds coordinator senders. Break that cycle even
        // when the parent disappears without a normal teardown command.
        let watch = tokio::spawn(async move {
            parent_tx.closed().await;
            if let Some(pool) = weak.upgrade() {
                let mut pool = pool.lock();
                if let Some(index) = pool
                    .idle
                    .iter()
                    .position(|child| commands.same_channel(&child.init.handle.cmd_tx))
                {
                    pool.evict(index);
                }
            }
        });
        pool.idle.push_back(Idle {
            init,
            thread,
            parent,
            policy,
            _watch: AbortOnDropHandle::new(watch),
        });
    }

    pub(super) async fn checkout(
        &self,
        id: &str,
        ctx: &SubagentSpawnContext,
        policy: Option<&serde_json::Value>,
        sender: Option<AgentMessageSender>,
    ) -> Result<Option<(SessionInitResult, SessionThread)>, &'static str> {
        let (idle, closing) = {
            let mut pool = self.pool.lock();
            let idle = pool
                .idle
                .iter()
                .position(|child| child.id() == id)
                .and_then(|i| pool.idle.remove(i));
            (idle, pool.closing.remove(id))
        };
        let closing = if let Some(child) = idle {
            let handle = &child.init.handle;
            let compatible = policy == Some(&child.policy)
                && !child.parent.is_closed()
                && ctx
                    .parent_cmd_tx
                    .as_ref()
                    .is_some_and(|tx| tx.same_channel(&child.parent));
            if compatible
                && tokio::time::timeout(UNPROMOTED_SESSION_THREAD_EXIT_TIMEOUT, async {
                    !handle.is_busy().await
                        && handle.refresh_subagent_sender(sender).await
                        && handle.chat_state_handle.reset_subagent_usage().await
                })
                .await
                .unwrap_or(false)
            {
                return Ok(Some((child.init, child.thread)));
            }
            child.shutdown();
            Some(child.thread)
        } else {
            closing
        };
        if let Some(thread) = closing
            && !await_session_thread_exit(&thread, UNPROMOTED_SESSION_THREAD_EXIT_TIMEOUT).await
        {
            self.pool.lock().closing.insert(id.to_owned(), thread);
            return Err("Previous subagent session is still shutting down");
        }
        Ok(None)
    }

    #[cfg(test)]
    pub(super) fn command_sender(&self, id: &str) -> Option<mpsc::UnboundedSender<SessionCommand>> {
        self.pool
            .lock()
            .idle
            .iter()
            .find(|child| child.id() == id)
            .map(|child| child.init.handle.cmd_tx.clone())
    }
}
