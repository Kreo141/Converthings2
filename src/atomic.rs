use crate::cancel::CancellationController;
use crate::error::{ConvertError, Result};
use crate::options::ConflictPolicy;
use std::fs::File;
use std::path::{Path, PathBuf};
use tempfile::{Builder, NamedTempFile, TempDir};

/// Ensures an output path's parent directory exists and validates conflict policy up front.
pub fn prepare_destination(dest: &Path, conflict: ConflictPolicy) -> Result<bool> {
    if dest.exists() {
        match conflict {
            ConflictPolicy::Fail => return Err(ConvertError::OutputExists(dest.to_path_buf())),
            ConflictPolicy::Skip => return Ok(false),
            ConflictPolicy::Overwrite => {}
        }
    }
    if let Some(parent) = dest.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent).map_err(|e| {
                ConvertError::io(format!("creating output directory {}", parent.display()), e)
            })?;
        }
    }
    Ok(true)
}

/// Atomic single-file writer backed by a sibling temporary file in the destination directory.
///
/// Guarantees that:
/// - Existing files are never overwritten or truncated on failure or cancellation.
/// - Partial outputs are automatically deleted on drop or Ctrl+C.
/// - Commit uses an atomic same-filesystem rename (`persist` / `persist_noclobber`).
pub struct AtomicOutput {
    dest: PathBuf,
    conflict: ConflictPolicy,
    temp: Option<NamedTempFile>,
    tracked_path: PathBuf,
}

impl AtomicOutput {
    /// Allocate a sibling temporary file in `dest`'s parent directory.
    ///
    /// `ext_hint` (e.g. `"mp4"` or `"png"`) is appended to the temporary filename so external
    /// tools like FFmpeg that inspect the output filename extension work cleanly.
    pub fn new(dest: PathBuf, conflict: ConflictPolicy, ext_hint: Option<&str>) -> Result<Self> {
        let parent = dest
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        std::fs::create_dir_all(parent).map_err(|e| {
            ConvertError::io(format!("creating output directory {}", parent.display()), e)
        })?;

        let suffix = match ext_hint {
            Some(ext) if !ext.is_empty() => format!(".{ext}"),
            _ => ".tmp".to_string(),
        };

        let temp = Builder::new()
            .prefix(".converthings-")
            .suffix(&suffix)
            .tempfile_in(parent)
            .map_err(|e| {
                ConvertError::io(
                    format!("creating temporary file in {}", parent.display()),
                    e,
                )
            })?;

        let tracked_path = temp.path().to_path_buf();
        CancellationController::global().register_temp_path(tracked_path.clone());

        Ok(Self {
            dest,
            conflict,
            temp: Some(temp),
            tracked_path,
        })
    }

    /// Path to the sibling temporary file (for external tools or readers/writers).
    pub fn temp_path(&self) -> &Path {
        &self.tracked_path
    }

    /// Mutable reference to the open temporary [`File`] handle for streaming writes.
    pub fn as_file_mut(&mut self) -> &mut File {
        self.temp
            .as_mut()
            .expect("AtomicOutput already committed")
            .as_file_mut()
    }

    /// Final destination path.
    pub fn dest_path(&self) -> &Path {
        &self.dest
    }

    /// Flush and atomically persist the temporary file into `dest`.
    pub fn commit(mut self) -> Result<PathBuf> {
        CancellationController::global().check()?;

        let temp = self
            .temp
            .take()
            .expect("AtomicOutput commit called more than once");

        // Flush buffers before atomic rename; ignore sync errors on filesystems that don't support it.
        let _ = temp.as_file().sync_all();

        let persist_res = match self.conflict {
            ConflictPolicy::Overwrite => temp.persist(&self.dest),
            ConflictPolicy::Fail | ConflictPolicy::Skip => temp.persist_noclobber(&self.dest),
        };

        CancellationController::global().unregister_temp_path(&self.tracked_path);

        match persist_res {
            Ok(_) => Ok(self.dest.clone()),
            Err(err) => {
                // Ensure temp file is cleaned up if persist failed (e.g. race with OutputExists).
                let _ = std::fs::remove_file(err.file.path());
                if err.error.kind() == std::io::ErrorKind::AlreadyExists {
                    Err(ConvertError::OutputExists(self.dest.clone()))
                } else {
                    Err(ConvertError::io(
                        format!("atomically persisting output to {}", self.dest.display()),
                        err.error,
                    ))
                }
            }
        }
    }
}

impl Drop for AtomicOutput {
    fn drop(&mut self) {
        if self.temp.is_some() {
            CancellationController::global().unregister_temp_path(&self.tracked_path);
        }
    }
}

/// Atomic staging directory in the destination parent directory for multi-file outputs
/// (e.g., `PDF -> N images`).
pub struct AtomicStageDir {
    dir: Option<TempDir>,
    tracked_path: PathBuf,
}

impl AtomicStageDir {
    pub fn in_parent(parent: &Path) -> Result<Self> {
        let dir_parent = if parent.as_os_str().is_empty() {
            Path::new(".")
        } else {
            parent
        };
        std::fs::create_dir_all(dir_parent).map_err(|e| {
            ConvertError::io(
                format!("creating output directory {}", dir_parent.display()),
                e,
            )
        })?;

        let dir = Builder::new()
            .prefix(".converthings-stage-")
            .tempdir_in(dir_parent)
            .map_err(|e| {
                ConvertError::io(
                    format!("creating staging directory in {}", dir_parent.display()),
                    e,
                )
            })?;

        let tracked_path = dir.path().to_path_buf();
        CancellationController::global().register_temp_path(tracked_path.clone());

        Ok(Self {
            dir: Some(dir),
            tracked_path,
        })
    }

    pub fn path(&self) -> &Path {
        &self.tracked_path
    }

    /// Atomically move a staged file into `dest`, respecting `conflict`.
    pub fn commit_file(
        staged_file: &Path,
        dest: &Path,
        conflict: ConflictPolicy,
    ) -> Result<PathBuf> {
        CancellationController::global().check()?;

        if dest.exists() {
            match conflict {
                ConflictPolicy::Fail => return Err(ConvertError::OutputExists(dest.to_path_buf())),
                ConflictPolicy::Skip => return Ok(dest.to_path_buf()),
                ConflictPolicy::Overwrite => {
                    // On Windows, `fs::rename` fails if destination exists; removing first
                    // after staging guarantees clean replacement on both Linux and Windows.
                    #[cfg(windows)]
                    {
                        let _ = std::fs::remove_file(dest);
                    }
                }
            }
        }

        std::fs::rename(staged_file, dest).map_err(|e| {
            ConvertError::io(
                format!(
                    "committing staged file {} -> {}",
                    staged_file.display(),
                    dest.display()
                ),
                e,
            )
        })?;
        Ok(dest.to_path_buf())
    }
}

impl Drop for AtomicStageDir {
    fn drop(&mut self) {
        if let Some(dir) = self.dir.take() {
            let _ = dir.close();
            CancellationController::global().unregister_temp_path(&self.tracked_path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn atomic_output_commits_and_respects_conflict_policy() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("out.txt");

        let mut out = AtomicOutput::new(dest.clone(), ConflictPolicy::Fail, Some("txt")).unwrap();
        out.as_file_mut().write_all(b"hello world").unwrap();
        out.commit().unwrap();
        assert_eq!(std::fs::read_to_string(&dest).unwrap(), "hello world");

        // Second write with Fail must not clobber existing file.
        let mut out2 = AtomicOutput::new(dest.clone(), ConflictPolicy::Fail, Some("txt")).unwrap();
        out2.as_file_mut().write_all(b"corrupted").unwrap();
        let err = out2.commit().unwrap_err();
        assert_eq!(err.exit_code(), crate::error::exit_code::OUTPUT_EXISTS);
        assert_eq!(std::fs::read_to_string(&dest).unwrap(), "hello world");

        // Overwrite succeeds atomically.
        let mut out3 =
            AtomicOutput::new(dest.clone(), ConflictPolicy::Overwrite, Some("txt")).unwrap();
        out3.as_file_mut().write_all(b"updated").unwrap();
        out3.commit().unwrap();
        assert_eq!(std::fs::read_to_string(&dest).unwrap(), "updated");
    }

    #[test]
    fn dropped_atomic_output_leaves_no_garbage() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("never_created.bin");
        let tmp_path = {
            let mut out =
                AtomicOutput::new(dest.clone(), ConflictPolicy::Overwrite, Some("bin")).unwrap();
            out.as_file_mut().write_all(b"partial").unwrap();
            out.temp_path().to_path_buf()
            // dropped without commit!
        };
        assert!(!dest.exists());
        assert!(!tmp_path.exists());
    }
}
