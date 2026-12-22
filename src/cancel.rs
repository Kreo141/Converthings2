use crate::error::{exit_code, ConvertError, Result};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};

/// Process-wide cross-platform cancellation controller (Linux `SIGINT` & Windows `Ctrl+C`).
///
/// Tracks active temporary files/directories so that if the user hits Ctrl+C:
/// - First signal: marks cancelled so workers immediately stop, kill child processes,
///   drop temporary files, and exit cleanly with code 130.
/// - Second signal: force-cleans tracked temporary paths and exits immediately with code 130.
pub struct CancellationController {
    cancelled: AtomicBool,
    signal_count: AtomicUsize,
    tracked_paths: Mutex<HashSet<PathBuf>>,
}

static CONTROLLER: OnceLock<CancellationController> = OnceLock::new();
static HANDLER_INSTALLED: OnceLock<()> = OnceLock::new();

impl CancellationController {
    fn new() -> Self {
        Self {
            cancelled: AtomicBool::new(false),
            signal_count: AtomicUsize::new(0),
            tracked_paths: Mutex::new(HashSet::new()),
        }
    }

    pub fn global() -> &'static Self {
        CONTROLLER.get_or_init(Self::new)
    }

    /// Install the global `ctrlc` signal handler once. Safe to call multiple times.
    pub fn install_signal_handler() {
        HANDLER_INSTALLED.get_or_init(|| {
            let _ = ctrlc::set_handler(|| {
                let ctrl = Self::global();
                let count = ctrl.signal_count.fetch_add(1, Ordering::SeqCst) + 1;
                ctrl.cancelled.store(true, Ordering::SeqCst);

                if count == 1 {
                    eprintln!("\nInterrupted (Ctrl+C) — cancelling active work and cleaning up...");
                } else {
                    ctrl.cleanup_all_tracked();
                    std::process::exit(exit_code::INTERRUPTED);
                }
            });
        });
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    pub fn check(&self) -> Result<()> {
        if self.is_cancelled() {
            Err(ConvertError::Cancelled)
        } else {
            Ok(())
        }
    }

    pub fn register_temp_path(&self, path: PathBuf) {
        if let Ok(mut guard) = self.tracked_paths.lock() {
            guard.insert(path);
        }
    }

    pub fn unregister_temp_path(&self, path: &Path) {
        if let Ok(mut guard) = self.tracked_paths.lock() {
            guard.remove(path);
        }
    }

    /// Best-effort removal of every tracked temporary file or directory.
    pub fn cleanup_all_tracked(&self) {
        if let Ok(mut guard) = self.tracked_paths.lock() {
            for path in guard.drain() {
                if path.is_dir() {
                    let _ = std::fs::remove_dir_all(&path);
                } else {
                    let _ = std::fs::remove_file(&path);
                }
            }
        }
    }
}
