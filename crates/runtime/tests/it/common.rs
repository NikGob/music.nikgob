#![allow(dead_code)]

use std::ops::Deref;
use std::sync::Arc;

use nikgob_runtime::{Playback, Runtime, RuntimeConfig, StreamSchedule};

/// A [`Runtime`] paired with an isolated temporary `library_dir` that is
/// removed only after the runtime shuts down.
pub struct TestRuntime {
    rt: Runtime,
    _dir: tempfile::TempDir,
}

impl TestRuntime {
    pub fn start(
        mut config: RuntimeConfig,
        playback: Box<dyn Playback>,
        on_change: Arc<dyn Fn() + Send + Sync>,
    ) -> Self {
        let dir = tempfile::tempdir().unwrap();
        config.library_dir = dir.path().to_path_buf();
        let rt = Runtime::start(config, playback, on_change);
        Self { rt, _dir: dir }
    }

    pub fn start_scheduled(
        mut config: RuntimeConfig,
        playback: Box<dyn Playback>,
        on_change: Arc<dyn Fn() + Send + Sync>,
        schedule: StreamSchedule,
    ) -> Self {
        let dir = tempfile::tempdir().unwrap();
        config.library_dir = dir.path().to_path_buf();
        let rt = Runtime::start_scheduled(config, playback, on_change, schedule);
        Self { rt, _dir: dir }
    }
}

impl Deref for TestRuntime {
    type Target = Runtime;

    fn deref(&self) -> &Runtime {
        &self.rt
    }
}
