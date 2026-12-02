//! A value that arrives from a background request: idle, in flight, ready or failed.
//! The UI polls it once per frame; nothing here blocks.

use crate::net::Task;

#[derive(Default)]
pub enum Load<T> {
    #[default]
    Idle,
    Busy(Task<Result<T, String>>),
    Ready(T),
    Failed(String),
}

impl<T: Send + 'static> Load<T> {
    pub fn start(
        ctx: &egui::Context,
        f: impl FnOnce() -> anyhow::Result<T> + Send + 'static,
    ) -> Self {
        Load::Busy(crate::net::run(ctx, move || {
            f().map_err(|e| format!("{e:#}"))
        }))
    }
}

impl<T> Load<T> {
    /// Move a finished request into `Ready`/`Failed`. Returns true when the state changed.
    pub fn poll(&mut self) -> bool {
        if let Load::Busy(task) = self
            && let Some(result) = task.poll()
        {
            *self = match result {
                Ok(v) => Load::Ready(v),
                Err(e) => Load::Failed(e),
            };
            return true;
        }
        false
    }

    pub fn ready(&self) -> Option<&T> {
        match self {
            Load::Ready(v) => Some(v),
            _ => None,
        }
    }

    pub fn ready_mut(&mut self) -> Option<&mut T> {
        match self {
            Load::Ready(v) => Some(v),
            _ => None,
        }
    }

    pub fn is_busy(&self) -> bool {
        matches!(self, Load::Busy(_))
    }

    pub fn is_idle(&self) -> bool {
        matches!(self, Load::Idle)
    }

    pub fn error(&self) -> Option<&str> {
        match self {
            Load::Failed(e) => Some(e),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_request_resolves_into_ready_or_failed() {
        let ctx = egui::Context::default();
        let mut ok: Load<u32> = Load::start(&ctx, || Ok(7));
        let mut bad: Load<u32> = Load::start(&ctx, || Err(anyhow::anyhow!("boom")));
        let end = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while (ok.is_busy() || bad.is_busy()) && std::time::Instant::now() < end {
            ok.poll();
            bad.poll();
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(ok.ready(), Some(&7));
        assert_eq!(bad.error(), Some("boom"));
    }
}
