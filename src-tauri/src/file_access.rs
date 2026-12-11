//! Which files an op may read or write (R7). The owner may use any file a
//! dialog gives them; an agent only files under the folders the owner listed
//! in Settings. Every read is limited to [`IMPORT_MAX_BYTES`].

use std::path::{Path, PathBuf};
use std::sync::{Arc, PoisonError, RwLock};

use railgraph_core::ops::{FileSource, OpError};

/// Largest file an import reads.
pub const IMPORT_MAX_BYTES: u64 = 256 * 1024 * 1024;

/// Who may touch which files.
#[derive(Debug, Clone)]
pub enum FileAccess {
    /// The owner, through a file dialog: any file.
    Owner,
    /// An agent: only files under these folders.
    Roots(Vec<PathBuf>),
}

fn refused(path: &str, reason: &str) -> OpError {
    OpError::InvalidArgument(format!("{path}: {reason}"))
}

fn canonical(path: &Path, shown: &str) -> Result<PathBuf, OpError> {
    path.canonicalize()
        .map_err(|e| refused(shown, &format!("cannot open it ({e})")))
}

impl FileAccess {
    /// Accept `path` only when it sits under a root (for an agent).
    fn check_under_roots(&self, canonical_path: &Path, shown: &str) -> Result<(), OpError> {
        let Self::Roots(roots) = self else {
            return Ok(());
        };
        if roots.is_empty() {
            return Err(refused(
                shown,
                "file access is off: the owner has listed no agent file folders in Settings",
            ));
        }
        let inside = roots
            .iter()
            .filter_map(|root| root.canonicalize().ok())
            .any(|root| canonical_path.starts_with(root));
        if inside {
            return Ok(());
        }
        Err(refused(
            shown,
            "outside the agent file folders listed in Settings",
        ))
    }

    /// The canonical path of a regular file that may be read.
    ///
    /// # Errors
    /// When the file is missing, not a regular file, too large, or outside
    /// the roots.
    pub fn readable(&self, path: &str) -> Result<PathBuf, OpError> {
        let resolved = canonical(Path::new(path), path)?;
        self.check_under_roots(&resolved, path)?;
        let metadata = std::fs::metadata(&resolved).map_err(|e| refused(path, &e.to_string()))?;
        if !metadata.is_file() {
            return Err(refused(path, "not a regular file"));
        }
        if metadata.len() > IMPORT_MAX_BYTES {
            return Err(refused(
                path,
                &format!(
                    "{} bytes is larger than the {IMPORT_MAX_BYTES}-byte limit",
                    metadata.len()
                ),
            ));
        }
        Ok(resolved)
    }

    /// The path a file may be written to: its folder must exist (and sit
    /// under a root), and an existing file there must be a regular file.
    ///
    /// # Errors
    /// When the folder is missing or outside the roots, or the target is not
    /// a regular file.
    pub fn writable(&self, path: &str) -> Result<PathBuf, OpError> {
        let target = Path::new(path);
        let name = target
            .file_name()
            .ok_or_else(|| refused(path, "no file name"))?;
        let parent = target
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let folder = canonical(parent, path)?;
        let resolved = folder.join(name);
        self.check_under_roots(&resolved, path)?;
        match std::fs::symlink_metadata(&resolved) {
            Ok(metadata) if !metadata.is_file() => {
                Err(refused(path, "exists and is not a regular file"))
            }
            _ => Ok(resolved),
        }
    }
}

impl FileSource for FileAccess {
    fn read(&self, path: &str) -> Result<Vec<u8>, OpError> {
        let resolved = self.readable(path)?;
        std::fs::read(&resolved).map_err(|e| refused(path, &e.to_string()))
    }
}

/// The agent's file folders, shared between Settings and the MCP server.
#[derive(Debug, Clone, Default)]
pub struct SharedRoots(Arc<RwLock<Vec<PathBuf>>>);

impl SharedRoots {
    pub fn set(&self, roots: Vec<PathBuf>) {
        *self.0.write().unwrap_or_else(PoisonError::into_inner) = roots;
    }

    /// What an agent may touch right now.
    pub fn access(&self) -> FileAccess {
        FileAccess::Roots(
            self.0
                .read()
                .unwrap_or_else(PoisonError::into_inner)
                .clone(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A temporary folder with an allowed root inside it and a file in and
    /// outside the root.
    struct Folders {
        base: PathBuf,
        root: PathBuf,
        inside: PathBuf,
        outside: PathBuf,
    }

    impl Folders {
        fn new() -> Self {
            let base =
                std::env::temp_dir().join(format!("railgraph-files-{}", uuid::Uuid::new_v4()));
            let root = base.join("exports");
            std::fs::create_dir_all(&root).expect("root");
            let inside = root.join("nsb.json");
            let outside = base.join("secret.json");
            std::fs::write(&inside, b"[]").expect("inside");
            std::fs::write(&outside, b"[]").expect("outside");
            Self {
                base,
                root,
                inside,
                outside,
            }
        }

        fn agent(&self) -> FileAccess {
            FileAccess::Roots(vec![self.root.clone()])
        }
    }

    impl Drop for Folders {
        fn drop(&mut self) {
            std::fs::remove_dir_all(&self.base).ok();
        }
    }

    fn text(path: &Path) -> String {
        path.to_string_lossy().into_owned()
    }

    #[test]
    fn agents_read_only_inside_their_roots() {
        let folders = Folders::new();
        let agent = folders.agent();
        assert_eq!(agent.read(&text(&folders.inside)).expect("inside"), b"[]");
        assert!(agent.read(&text(&folders.outside)).is_err());
        let escape = folders.root.join("..").join("secret.json");
        assert!(agent.read(&text(&escape)).is_err(), ".. is resolved first");
        assert!(
            agent.read(&text(&folders.root)).is_err(),
            "folders are not files"
        );
        assert!(FileAccess::Roots(Vec::new())
            .read(&text(&folders.inside))
            .is_err());
        assert!(FileAccess::Owner.read(&text(&folders.outside)).is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_out_of_a_root_are_refused() {
        let folders = Folders::new();
        let link = folders.root.join("link.json");
        std::os::unix::fs::symlink(&folders.outside, &link).expect("symlink");
        assert!(folders.agent().read(&text(&link)).is_err());
    }

    #[test]
    fn writes_need_an_existing_folder_inside_a_root() {
        let folders = Folders::new();
        let agent = folders.agent();
        let target = folders.root.join("export.rgproject");
        let written = agent.writable(&text(&target)).expect("inside");
        assert_eq!(written.file_name(), target.file_name());
        assert!(written.starts_with(folders.root.canonicalize().expect("root")));
        assert!(agent
            .writable(&text(&folders.base.join("export.rgproject")))
            .is_err());
        assert!(agent
            .writable(&text(&folders.root.join("missing").join("x.rgproject")))
            .is_err());
        assert!(
            agent.writable(&text(&folders.root)).is_err(),
            "an existing folder"
        );
    }

    #[test]
    fn shared_roots_follow_settings() {
        let folders = Folders::new();
        let shared = SharedRoots::default();
        assert!(shared.access().read(&text(&folders.inside)).is_err());
        shared.set(vec![folders.root.clone()]);
        assert!(shared.access().read(&text(&folders.inside)).is_ok());
    }
}
