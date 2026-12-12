//! Saved projects on disk: `<app data>/projects/<id>.rgproject`, the trash
//! at `<app data>/trash/<id>.<unix seconds>.rgproject`, files an export
//! replaced at `<app data>/trash-files/<unix seconds>.<n>.<file name>`, and
//! the current project id in `<app data>/config.json`.

use std::path::{Path, PathBuf};

use railgraph_core::models::{Project, ProjectMetadata};
use serde::{Deserialize, Serialize};

/// Days a deleted project stays in the trash before it is purged.
pub const TRASH_RETENTION_DAYS: u64 = 30;
const SECONDS_PER_DAY: u64 = 86_400;
const PROJECT_EXTENSION: &str = "rgproject";
const PROJECTS_DIR: &str = "projects";
const TRASH_DIR: &str = "trash";
/// Files outside the library that an export replaced, kept as long as the
/// trash keeps projects.
pub(crate) const TRASHED_FILES_DIR: &str = "trash-files";
const CONFIG_FILE: &str = "config.json";

#[derive(Serialize, Deserialize, Default)]
struct AppConfig {
    current_project_id: Option<String>,
}

/// A project in the trash.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TrashEntry {
    /// The trash file name, which `RestoreFromTrash` takes.
    pub entry: String,
    pub id: String,
    pub name: String,
    /// When it was deleted, RFC 3339.
    pub deleted_at: String,
}

/// Suffix of the temporary file a write goes to before it replaces the
/// target.
const TEMP_SUFFIX: &str = "tmp";

/// Numbers temporary files, so writes in flight never share one.
static TEMP_FILES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Write `bytes` to `path` atomically: to a temporary file beside it, synced,
/// then renamed over `path`, so a crash or a full disk never leaves a
/// half-written file in its place.
///
/// # Errors
/// When the temporary file cannot be written or renamed; it is removed.
pub fn write_atomically(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write as _;

    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| std::io::Error::other(format!("{} has no file name", path.display())))?;
    let number = TEMP_FILES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let temp = path.with_file_name(format!(
        "{name}.{}.{number}.{TEMP_SUFFIX}",
        std::process::id()
    ));
    let written = std::fs::File::create(&temp).and_then(|mut file| {
        file.write_all(bytes)?;
        file.sync_all()
    });
    let result = written.and_then(|()| std::fs::rename(&temp, path));
    if result.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    result
}

/// The id of the process that wrote a temporary file `write_atomically`
/// named, or `None` for any other name.
fn temp_file_writer(name: &str) -> Option<u32> {
    let stem = name.strip_suffix(TEMP_SUFFIX)?.strip_suffix('.')?;
    let mut parts = stem.rsplitn(3, '.');
    parts.next()?.parse::<u64>().ok()?;
    let pid = parts.next()?.parse().ok()?;
    parts.next().filter(|target| !target.is_empty())?;
    Some(pid)
}

/// Remove the temporary files in `dir` that writes of other processes left
/// behind when they stopped between writing and renaming. Returns how many
/// were removed.
fn remove_stale_temp_files(dir: &Path) -> Result<usize, String> {
    let own = std::process::id();
    let mut removed = 0;
    for name in file_names(dir)? {
        if temp_file_writer(&name).is_none_or(|pid| pid == own) {
            continue;
        }
        match std::fs::remove_file(dir.join(&name)) {
            Ok(()) => removed += 1,
            Err(e) => log::warn!("Could not remove the leftover file {name}: {e}"),
        }
    }
    Ok(removed)
}

/// Seconds since the Unix epoch.
#[must_use]
pub fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

fn trash_file_name(id: uuid::Uuid, deleted_unix: u64) -> String {
    format!("{id}.{deleted_unix}.{PROJECT_EXTENSION}")
}

/// The project id and deletion time in a trash file name.
fn parse_trash_file_name(name: &str) -> Option<(uuid::Uuid, u64)> {
    let stem = name.strip_suffix(PROJECT_EXTENSION)?.strip_suffix('.')?;
    let (id, deleted) = stem.rsplit_once('.')?;
    Some((uuid::Uuid::parse_str(id).ok()?, deleted.parse().ok()?))
}

fn rfc3339(unix: u64) -> String {
    i64::try_from(unix)
        .ok()
        .and_then(|seconds| chrono::DateTime::from_timestamp(seconds, 0))
        .map(|time| time.to_rfc3339())
        .unwrap_or_default()
}

fn parse_project_id(id: &str) -> Result<uuid::Uuid, String> {
    uuid::Uuid::parse_str(id).map_err(|_| format!("Invalid project id: {id}"))
}

fn read_project(path: &Path) -> Result<Project, String> {
    let bytes =
        std::fs::read(path).map_err(|e| format!("Failed to read {}: {e}", path.display()))?;
    Project::from_bytes(&bytes)
}

fn file_names(dir: &Path) -> Result<Vec<String>, String> {
    if !dir.exists() {
        return Ok(Vec::new());
    }
    let entries =
        std::fs::read_dir(dir).map_err(|e| format!("Failed to read {}: {e}", dir.display()))?;
    Ok(entries
        .flatten()
        .filter_map(|entry| entry.file_name().to_str().map(str::to_string))
        .collect())
}

/// The project files under one app data directory.
pub struct ProjectLibrary {
    projects: PathBuf,
    trash: PathBuf,
    config: PathBuf,
    trashed_files: PathBuf,
}

impl ProjectLibrary {
    /// The library under `data_dir`, creating its folders. Temporary files
    /// that earlier processes left in the projects folder when they stopped
    /// in the middle of a write are removed.
    ///
    /// # Errors
    /// When the folders cannot be created or the projects folder read.
    pub fn open(data_dir: &Path) -> Result<Self, String> {
        let library = Self {
            projects: data_dir.join(PROJECTS_DIR),
            trash: data_dir.join(TRASH_DIR),
            config: data_dir.join(CONFIG_FILE),
            trashed_files: data_dir.join(TRASHED_FILES_DIR),
        };
        for dir in [&library.projects, &library.trash, &library.trashed_files] {
            std::fs::create_dir_all(dir)
                .map_err(|e| format!("Failed to create {}: {e}", dir.display()))?;
        }
        let removed = remove_stale_temp_files(&library.projects)?;
        if removed > 0 {
            log::info!("Removed {removed} temporary files left by interrupted saves");
        }
        Ok(library)
    }

    pub fn projects_dir(&self) -> &Path {
        &self.projects
    }

    /// Path of a saved project. The id must be a UUID, so it cannot leave
    /// the projects directory.
    ///
    /// # Errors
    /// When `id` is not a UUID.
    pub fn project_path(&self, id: &str) -> Result<PathBuf, String> {
        let id = parse_project_id(id)?;
        Ok(self.projects.join(format!("{id}.{PROJECT_EXTENSION}")))
    }

    /// Metadata of every saved project that loads.
    ///
    /// # Errors
    /// When the projects directory cannot be read.
    pub fn list(&self) -> Result<Vec<ProjectMetadata>, String> {
        Ok(file_names(&self.projects)?
            .into_iter()
            .filter_map(|name| {
                let id = name.strip_suffix(PROJECT_EXTENSION)?.strip_suffix('.')?;
                parse_project_id(id).ok()?;
                Self::metadata(&self.projects.join(&name), id)
            })
            .collect())
    }

    fn metadata(path: &Path, id: &str) -> Option<ProjectMetadata> {
        let project = read_project(path).ok()?;
        let updated_at = std::fs::metadata(path)
            .and_then(|m| m.modified())
            .map(|time| chrono::DateTime::<chrono::Utc>::from(time).to_rfc3339())
            .unwrap_or_default();
        Some(ProjectMetadata {
            id: id.to_string(),
            name: project.metadata.name,
            created_at: updated_at.clone(),
            updated_at,
        })
    }

    /// # Errors
    /// When the id is invalid or the file is missing or unreadable.
    pub fn read(&self, id: &str) -> Result<Project, String> {
        read_project(&self.project_path(id)?)
    }

    /// The saved bytes of a project.
    ///
    /// # Errors
    /// When the id is invalid or the file is missing.
    pub fn read_bytes(&self, id: &str) -> Result<Vec<u8>, String> {
        let path = self.project_path(id)?;
        std::fs::read(&path).map_err(|e| format!("Failed to read project {id}: {e}"))
    }

    /// # Errors
    /// When the project cannot be serialized or written.
    pub fn write(&self, project: &Project) -> Result<(), String> {
        let bytes = project.serialize_to_bytes()?;
        write_atomically(&self.project_path(&project.metadata.id)?, &bytes)
            .map_err(|e| format!("Failed to write project: {e}"))
    }

    pub fn current_id(&self) -> Option<String> {
        std::fs::read_to_string(&self.config)
            .ok()
            .and_then(|text| serde_json::from_str::<AppConfig>(&text).ok())
            .and_then(|config| config.current_project_id)
    }

    /// # Errors
    /// When the config file cannot be written.
    pub fn set_current_id(&self, id: &str) -> Result<(), String> {
        let config = AppConfig {
            current_project_id: Some(id.to_string()),
        };
        let json = serde_json::to_string_pretty(&config)
            .map_err(|e| format!("Failed to serialize config: {e}"))?;
        std::fs::write(&self.config, json).map_err(|e| format!("Failed to write config: {e}"))
    }

    /// Move a saved project to the trash at time `now` (Unix seconds).
    ///
    /// # Errors
    /// When the project does not exist or cannot be moved.
    pub fn trash(&self, id: &str, now: u64) -> Result<TrashEntry, String> {
        let uuid = parse_project_id(id)?;
        let source = self.project_path(id)?;
        let name = read_project(&source)?.metadata.name;
        let entry = trash_file_name(uuid, now);
        std::fs::rename(&source, self.trash.join(&entry))
            .map_err(|e| format!("Failed to move project {id} to the trash: {e}"))?;
        Ok(TrashEntry {
            entry,
            id: uuid.to_string(),
            name,
            deleted_at: rfc3339(now),
        })
    }

    /// Trashed projects, newest first.
    ///
    /// # Errors
    /// When the trash directory cannot be read.
    pub fn list_trash(&self) -> Result<Vec<TrashEntry>, String> {
        let mut entries: Vec<(u64, TrashEntry)> = file_names(&self.trash)?
            .into_iter()
            .filter_map(|entry| {
                let (id, deleted) = parse_trash_file_name(&entry)?;
                let name = read_project(&self.trash.join(&entry)).ok()?.metadata.name;
                let item = TrashEntry {
                    id: id.to_string(),
                    name,
                    deleted_at: rfc3339(deleted),
                    entry,
                };
                Some((deleted, item))
            })
            .collect();
        entries.sort_by_key(|entry| std::cmp::Reverse(entry.0));
        Ok(entries.into_iter().map(|(_, entry)| entry).collect())
    }

    /// Move a trashed project back. Returns its id.
    ///
    /// # Errors
    /// When the entry is not a trash file name, is missing, or a saved
    /// project already has its id.
    pub fn restore(&self, entry: &str) -> Result<String, String> {
        let (id, _) =
            parse_trash_file_name(entry).ok_or_else(|| format!("Not a trash entry: {entry}"))?;
        let source = self.trash.join(entry);
        if !source.is_file() {
            return Err(format!("Trash entry {entry} not found"));
        }
        let target = self.project_path(&id.to_string())?;
        if target.exists() {
            return Err(format!("A saved project already has id {id}"));
        }
        std::fs::rename(&source, &target).map_err(|e| format!("Failed to restore {entry}: {e}"))?;
        Ok(id.to_string())
    }

    /// Write `bytes` to `target`, a file outside the library, atomically
    /// (through a temporary file beside it). A file already there is copied
    /// to the trashed files first, where it stays as long as trashed
    /// projects; the copy is removed again when the write fails. Returns
    /// where the old file went.
    ///
    /// # Errors
    /// When the target is not a regular file, the old file cannot be kept,
    /// or the write fails; the target is then unchanged.
    pub fn replace_file(
        &self,
        target: &Path,
        bytes: &[u8],
        now: u64,
    ) -> Result<Option<PathBuf>, String> {
        let kept = match std::fs::symlink_metadata(target) {
            Ok(metadata) if metadata.is_file() => Some(self.keep_trashed_copy(target, now)?),
            Ok(_) => return Err(format!("{} is not a regular file", target.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(format!("Failed to read {}: {e}", target.display())),
        };
        if let Err(e) = write_atomically(target, bytes) {
            if let Some(copy) = &kept {
                let _ = std::fs::remove_file(copy);
            }
            return Err(format!("Failed to write {}: {e}", target.display()));
        }
        Ok(kept)
    }

    /// Copy `file` into the trashed files as `<now>.<n>.<file name>`, with
    /// the first `n` not taken.
    fn keep_trashed_copy(&self, file: &Path, now: u64) -> Result<PathBuf, String> {
        let name = file
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| format!("{} has no file name", file.display()))?;
        let mut number = 0_u32;
        let mut copy = self.trashed_files.join(format!("{now}.{number}.{name}"));
        while copy.exists() {
            number += 1;
            copy = self.trashed_files.join(format!("{now}.{number}.{name}"));
        }
        std::fs::copy(file, &copy)
            .map_err(|e| format!("Failed to keep the old {} in the trash: {e}", file.display()))?;
        Ok(copy)
    }

    /// Delete trash entries and trashed files older than
    /// `TRASH_RETENTION_DAYS` at time `now` (Unix seconds). Returns how many
    /// were deleted.
    ///
    /// # Errors
    /// When a trash directory cannot be read.
    pub fn purge_trash(&self, now: u64) -> Result<usize, String> {
        let cutoff = now.saturating_sub(TRASH_RETENTION_DAYS * SECONDS_PER_DAY);
        let entries = file_names(&self.trash)?.into_iter().filter_map(|entry| {
            let (_, deleted) = parse_trash_file_name(&entry)?;
            Some((self.trash.join(entry), deleted))
        });
        let files = file_names(&self.trashed_files)?.into_iter().filter_map(|name| {
            let deleted = name.split_once('.')?.0.parse().ok()?;
            Some((self.trashed_files.join(name), deleted))
        });
        let mut purged = 0;
        for (path, deleted) in entries.chain(files) {
            if deleted >= cutoff {
                continue;
            }
            match std::fs::remove_file(&path) {
                Ok(()) => purged += 1,
                Err(e) => log::warn!("Could not purge {}: {e}", path.display()),
            }
        }
        Ok(purged)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A library in a fresh temporary directory, removed on drop.
    pub(crate) struct TempLibrary {
        pub dir: PathBuf,
        pub library: ProjectLibrary,
    }

    impl TempLibrary {
        pub(crate) fn new() -> Self {
            let dir =
                std::env::temp_dir().join(format!("railgraph-library-{}", uuid::Uuid::new_v4()));
            let library = ProjectLibrary::open(&dir).expect("library");
            Self { dir, library }
        }
    }

    impl Drop for TempLibrary {
        fn drop(&mut self) {
            std::fs::remove_dir_all(&self.dir).ok();
        }
    }

    fn saved(library: &ProjectLibrary, name: &str) -> Project {
        let project = Project::new_with_name(name.to_string());
        library.write(&project).expect("write");
        project
    }

    #[test]
    fn delete_moves_to_the_trash_and_restore_brings_it_back() {
        let temp = TempLibrary::new();
        let library = &temp.library;
        let project = saved(library, "Vestlandet");
        let id = project.metadata.id.clone();
        let entry = library.trash(&id, 1_765_000_000).expect("trash");
        assert_eq!(entry.entry, format!("{id}.1765000000.rgproject"));
        assert!(library.list().expect("list").is_empty());
        assert_eq!(library.list_trash().expect("trash"), vec![entry.clone()]);
        assert_eq!(entry.name, "Vestlandet");

        assert_eq!(library.restore(&entry.entry).expect("restore"), id);
        assert_eq!(library.list().expect("list")[0].name, "Vestlandet");
        assert!(library.list_trash().expect("trash").is_empty());
        assert!(library.restore(&entry.entry).is_err(), "already restored");
    }

    #[test]
    fn restore_refuses_bad_entries_and_existing_ids() {
        let temp = TempLibrary::new();
        let library = &temp.library;
        let project = saved(library, "Bybanen");
        let id = project.metadata.id.clone();
        let entry = library.trash(&id, 100).expect("trash");
        library.write(&project).expect("saved again");
        assert!(library.restore(&entry.entry).is_err());
        assert!(library.restore("../config.json").is_err());
        assert!(library.restore(&format!("{id}.x.rgproject")).is_err());
        assert!(library.trash("../escape", 1).is_err());
    }

    #[test]
    fn purge_removes_entries_older_than_thirty_days() {
        let temp = TempLibrary::new();
        let library = &temp.library;
        let now = 1_765_000_000;
        let day = SECONDS_PER_DAY;
        let old = saved(library, "Old");
        let edge = saved(library, "Edge");
        let recent = saved(library, "Recent");
        library
            .trash(&old.metadata.id, now - 31 * day)
            .expect("old");
        library
            .trash(&edge.metadata.id, now - TRASH_RETENTION_DAYS * day)
            .expect("edge");
        library
            .trash(&recent.metadata.id, now - day)
            .expect("recent");
        assert_eq!(library.purge_trash(now).expect("purge"), 1);
        let names: Vec<String> = library
            .list_trash()
            .expect("trash")
            .into_iter()
            .map(|entry| entry.name)
            .collect();
        assert_eq!(names, vec!["Recent".to_string(), "Edge".to_string()]);
    }

    /// A process id no test process has: the largest a `u32` holds.
    const OTHER_PROCESS: u32 = u32::MAX;

    #[test]
    fn opening_the_library_removes_temporary_files_other_processes_left() {
        let temp = TempLibrary::new();
        let project = saved(&temp.library, "Vossebanen");
        let target = temp
            .library
            .project_path(&project.metadata.id)
            .expect("path");
        let name = target.file_name().and_then(|n| n.to_str()).expect("name");
        let projects = temp.library.projects_dir();
        let crashed = projects.join(format!("{name}.{OTHER_PROCESS}.3.{TEMP_SUFFIX}"));
        let in_flight = projects.join(format!("{name}.{}.4.{TEMP_SUFFIX}", std::process::id()));
        let unrelated = projects.join(format!("notes.{TEMP_SUFFIX}"));
        for path in [&crashed, &in_flight, &unrelated] {
            std::fs::write(path, b"partial").expect("temp file");
        }

        let reopened = ProjectLibrary::open(&temp.dir).expect("reopen");
        assert!(!crashed.exists(), "another process's leftover is removed");
        assert!(in_flight.exists(), "this process's write in flight stays");
        assert!(unrelated.exists(), "files the library did not write stay");
        assert_eq!(reopened.list().expect("list").len(), 1);
    }

    #[test]
    fn an_atomic_write_replaces_the_whole_target_and_leaves_no_temporary_file() {
        let temp = TempLibrary::new();
        let target = temp.library.projects_dir().join("timetable.json");
        write_atomically(&target, b"a longer first version").expect("first");
        write_atomically(&target, b"short").expect("second");
        assert_eq!(std::fs::read(&target).expect("read"), b"short");
        let names = file_names(temp.library.projects_dir()).expect("names");
        assert_eq!(names, vec!["timetable.json".to_string()]);
    }

    #[test]
    fn a_failed_atomic_write_leaves_the_target_and_no_temporary_file() {
        let temp = TempLibrary::new();
        // A rename onto a folder that holds a file fails.
        let target = temp.library.projects_dir().join("occupied");
        std::fs::create_dir(&target).expect("folder");
        std::fs::write(target.join("kept.txt"), b"kept").expect("file");
        assert!(write_atomically(&target, b"new bytes").is_err());
        assert!(target.is_dir());
        assert_eq!(
            std::fs::read(target.join("kept.txt")).expect("read"),
            b"kept"
        );
        let names = file_names(temp.library.projects_dir()).expect("names");
        assert_eq!(names, vec!["occupied".to_string()]);
    }

    #[test]
    fn purge_removes_trashed_files_older_than_thirty_days() {
        let temp = TempLibrary::new();
        let now = 1_765_000_000;
        let target = temp.dir.join("timetable.json");
        std::fs::write(&target, b"v1").expect("v1");
        let old = temp
            .library
            .replace_file(&target, b"v2", now - 31 * SECONDS_PER_DAY)
            .expect("v2")
            .expect("kept");
        let recent = temp
            .library
            .replace_file(&target, b"v3", now - SECONDS_PER_DAY)
            .expect("v3")
            .expect("kept");
        assert_eq!(temp.library.purge_trash(now).expect("purge"), 1);
        assert!(!old.exists());
        assert_eq!(std::fs::read(&recent).expect("recent"), b"v2");
    }

    #[test]
    fn replacing_a_file_keeps_the_old_one_in_the_trash() {
        let temp = TempLibrary::new();
        let folder = temp.dir.join("exports");
        std::fs::create_dir(&folder).expect("folder");
        let target = folder.join("vestlandet.rgproject");
        assert_eq!(
            temp.library.replace_file(&target, b"first", 100).expect("new"),
            None,
            "nothing to keep"
        );
        let kept = temp
            .library
            .replace_file(&target, b"second", 100)
            .expect("replace")
            .expect("kept");
        assert_eq!(std::fs::read(&target).expect("target"), b"second");
        assert_eq!(std::fs::read(&kept).expect("kept"), b"first");
        assert!(kept.starts_with(temp.dir.join(TRASHED_FILES_DIR)));
        let again = temp
            .library
            .replace_file(&target, b"third", 100)
            .expect("replace")
            .expect("kept");
        assert_ne!(again, kept, "a second copy in the same second gets its own name");
        assert_eq!(std::fs::read(&kept).expect("kept"), b"first");
        let names = file_names(&folder).expect("names");
        assert_eq!(names, vec!["vestlandet.rgproject".to_string()]);
    }

    #[cfg(unix)]
    #[test]
    fn a_failed_replace_leaves_the_target_and_no_temporary_or_kept_file() {
        use std::os::unix::fs::PermissionsExt as _;

        const READ_ONLY: u32 = 0o555;
        const WRITABLE: u32 = 0o755;
        let temp = TempLibrary::new();
        let folder = temp.dir.join("exports");
        std::fs::create_dir(&folder).expect("folder");
        let target = folder.join("vestlandet.rgproject");
        std::fs::write(&target, b"old").expect("old");
        let set_mode = |mode| {
            std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(mode))
                .expect("permissions");
        };
        set_mode(READ_ONLY);
        let result = temp.library.replace_file(&target, b"new", 100);
        set_mode(WRITABLE);
        assert!(result.is_err(), "a read-only folder takes no temporary file");
        assert_eq!(std::fs::read(&target).expect("target"), b"old");
        let names = file_names(&folder).expect("names");
        assert_eq!(names, vec!["vestlandet.rgproject".to_string()]);
        let kept = file_names(&temp.dir.join(TRASHED_FILES_DIR)).expect("kept");
        assert!(kept.is_empty(), "{kept:?}");
    }

    #[test]
    fn the_current_project_id_round_trips() {
        let temp = TempLibrary::new();
        assert_eq!(temp.library.current_id(), None);
        temp.library.set_current_id("abc").expect("set");
        assert_eq!(temp.library.current_id().as_deref(), Some("abc"));
    }
}
