use super::{is_link, Dir};
use serde::{Deserialize, Serialize};
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Component, Path, PathBuf};

#[derive(Debug, PartialEq, Eq, Deserialize, Serialize)]
pub(super) struct FileId(u64, u64);

impl FileId {
    // The filename can identify the project even if the payload cannot be read.
    fn journal_prefix(&self) -> String {
        format!("v1-{:016x}-{:016x}--", self.0, self.1)
    }

    #[cfg(unix)]
    pub(super) fn of(file: &File) -> io::Result<Self> {
        use std::os::unix::fs::MetadataExt;
        let metadata = file.metadata()?;
        Ok(Self(metadata.dev(), metadata.ino()))
    }

    #[cfg(windows)]
    pub(super) fn of(file: &File) -> io::Result<Self> {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Storage::FileSystem::{GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION};
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(
            u64::from(info.dwVolumeSerialNumber),
            (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow),
        ))
    }
}

#[derive(Deserialize, Serialize)]
pub(super) struct Backup {
    pub(super) path: PathBuf,
    pub(super) index: usize,
    pub(super) id: FileId,
}

#[derive(Deserialize, Serialize)]
pub(super) struct Journal {
    pub(super) root: PathBuf,
    pub(super) root_id: FileId,
    pub(super) scratch: PathBuf,
    pub(super) scratch_id: FileId,
    pub(super) directories: Vec<PathBuf>,
    pub(super) backups: Vec<Backup>,
}

#[derive(Deserialize)]
struct JournalOwner {
    root: PathBuf,
}

pub(super) struct Recovery {
    directory: PathBuf,
    _lock: File,
}

impl Recovery {
    pub(super) fn lock(root: &Path, project: &Dir) -> io::Result<Self> {
        #[cfg(not(test))]
        {
            Self::lock_preferred(root, project, &baudet_store::data_dir(), &baudet_store::default_data_dir())
        }
        #[cfg(test)]
        {
            static TEST_DATA_DIR: std::sync::OnceLock<tempfile::TempDir> = std::sync::OnceLock::new();
            Self::lock_in(root, project, TEST_DATA_DIR.get_or_init(|| tempfile::tempdir().unwrap()).path())
        }
    }

    fn lock_preferred(root: &Path, project: &Dir, home: &Path, fallback: &Path) -> io::Result<Self> {
        fs::create_dir_all(home)?;
        let home = home.canonicalize()?;
        if home.starts_with(root) {
            fs::create_dir_all(fallback)?;
            return Self::lock_in(root, project, fallback);
        }
        Self::lock_in(root, project, &home)
    }

    pub(super) fn lock_in(root: &Path, project: &Dir, home: &Path) -> io::Result<Self> {
        let home = home.canonicalize()?;
        if home.starts_with(root) {
            return Err(io::Error::other("writeback recovery requires a Baudet data directory outside the project"));
        }
        let directory = home.join("writeback-recovery");
        let mut builder = fs::DirBuilder::new();
        builder.recursive(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        match builder.create(&directory) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
        let metadata = fs::symlink_metadata(&directory)?;
        if !metadata.is_dir() || directory.canonicalize()? != directory {
            return Err(io::Error::other("writeback recovery directory must be a regular directory"));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if metadata.uid() != unsafe { libc::geteuid() } || metadata.mode() & 0o077 != 0 {
                return Err(io::Error::other("writeback recovery directory must be private"));
            }
        }
        let project_id = FileId::of(&project.try_clone()?.into_std_file())?;
        let lock_name = format!("{}lock", project_id.journal_prefix());
        let lock =
            File::options().create(true).truncate(false).read(true).write(true).open(directory.join(lock_name))?;
        lock.lock()?;
        Ok(Self { directory, _lock: lock })
    }

    pub(super) fn record(&self, journal: &Journal) -> io::Result<PathBuf> {
        let mut pending = tempfile::NamedTempFile::new_in(&self.directory)?;
        serde_json::to_writer(&mut pending, journal)?;
        pending.flush()?;
        pending.as_file().sync_all()?;
        let name = format!("{}{}.json", journal.root_id.journal_prefix(), journal.scratch.display());
        let path = self.directory.join(name);
        pending.persist_noclobber(&path)?;
        if let Err(error) = sync_directory(&self.directory) {
            let _ = fs::remove_file(&path);
            return Err(error);
        }
        Ok(path)
    }

    pub(super) fn recover(&self, root: &Path, project: &Dir) -> io::Result<()> {
        let prefix = FileId::of(&project.try_clone()?.into_std_file())?.journal_prefix();
        let mut skipped = 0;
        let mut blocked = None;
        let mut pending = Vec::new();
        for entry in fs::read_dir(&self.directory)? {
            let entry = entry?;
            let path = entry.path();
            let done = match path.extension().and_then(|extension| extension.to_str()) {
                Some("json") => false,
                Some("done") => true,
                _ => continue,
            };
            let Some(name) = path.file_stem().and_then(|stem| stem.to_str()) else {
                continue;
            };
            let (owner, scratch) = match name.split_once("--") {
                Some((owner, scratch)) if owner.starts_with("v1-") => (Some(owner), scratch),
                _ => (None, name),
            };
            if !scratch.starts_with("baudet-project-") {
                continue;
            }

            // Even a legacy journal with no readable root can be linked by its
            // uniquely named project backup. Never parse another identified project's payload.
            let has_backup = match project.symlink_metadata(scratch) {
                Ok(_) => true,
                Err(error) if error.kind() == io::ErrorKind::NotFound => false,
                Err(error) => return Err(error),
            };
            let mut belongs = owner.is_some_and(|owner| owner == prefix.trim_end_matches("--")) || has_backup;
            if owner.is_some() && !belongs {
                continue;
            }

            let result = (|| -> io::Result<Option<Journal>> {
                if !entry.file_type()?.is_file() {
                    return Err(io::Error::other("the journal is not a regular file"));
                }
                if !belongs {
                    let owner: JournalOwner = serde_json::from_reader(File::open(&path)?)?;
                    if owner.root != root {
                        return Ok(None);
                    }
                    belongs = true;
                }
                let journal: Journal = serde_json::from_reader(File::open(&path)?)?;
                if journal.root != root || journal.scratch != Path::new(scratch) {
                    return Err(io::Error::other("the journal does not match the project or backup directory"));
                }
                Ok(Some(journal))
            })();

            match result {
                Ok(Some(journal)) => pending.push((path, done, journal)),
                Ok(None) => {}
                Err(error) if belongs => {
                    blocked.get_or_insert_with(|| (path.clone(), root.join(scratch), error));
                }
                Err(_) => skipped += 1,
            }
        }

        if let Some((path, backup, error)) = blocked {
            return Err(recovery_error(&path, &backup, &error, skipped));
        }
        for (path, done, journal) in pending {
            let result = if done {
                self.cleanup(&path, project, &journal)
            } else {
                journal.restore(project).and_then(|()| self.finish(&path, project, &journal))
            };
            if let Err(error) = result {
                let completed = path.with_extension("done");
                let path = if !done && completed.is_file() { completed } else { path };
                return Err(recovery_error(&path, &root.join(&journal.scratch), &error, skipped));
            }
        }
        Ok(())
    }

    pub(super) fn finish(&self, path: &Path, project: &Dir, journal: &Journal) -> io::Result<()> {
        let done = path.with_extension("done");
        fs::rename(path, &done)?;
        sync_directory(&self.directory)?;
        self.cleanup(&done, project, journal)
    }

    fn cleanup(&self, done: &Path, project: &Dir, journal: &Journal) -> io::Result<()> {
        journal.validate(project)?;
        match journal.open_scratch(project) {
            Ok(scratch) => {
                drop(scratch);
                project.remove_dir_all(&journal.scratch)?;
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        fs::remove_file(done)?;
        sync_directory(&self.directory)
    }
}

fn recovery_error(path: &Path, backup: &Path, error: &io::Error, skipped: usize) -> io::Error {
    let skipped = if skipped == 0 {
        String::new()
    } else {
        format!(" Skipped {skipped} unreadable journal(s) with no matching project.")
    };
    io::Error::other(format!(
        "Project writeback is paused because recovery needs attention: {error}. Journal: {}. Backup directory: {}. Review the backup and restore missing originals without overwriting newer edits. Once recovery has been checked and no writeback is running, move the journal and remaining backups to a safe location outside the project, then retry.{skipped}",
        path.display(),
        backup.display(),
    ))
}

impl Journal {
    fn validate(&self, project: &Dir) -> io::Result<()> {
        if FileId::of(&project.try_clone()?.into_std_file())? != self.root_id
            || self.scratch.components().count() != 1
            || !self.scratch.to_string_lossy().starts_with("baudet-project-")
            || self.directories.iter().chain(self.backups.iter().map(|backup| &backup.path)).any(|path| {
                path.as_os_str().is_empty()
                    || path.components().any(|component| !matches!(component, Component::Normal(_)))
                    || path.starts_with(&self.scratch)
            })
        {
            return Err(io::Error::other("invalid writeback recovery paths or changed project identity"));
        }
        Ok(())
    }

    fn open_scratch(&self, project: &Dir) -> io::Result<Dir> {
        let scratch = open_directory(project, &self.scratch)?;
        if FileId::of(&scratch.try_clone()?.into_std_file())? != self.scratch_id {
            return Err(io::Error::other("the writeback backup directory was replaced"));
        }
        Ok(scratch)
    }

    fn restore(&self, project: &Dir) -> io::Result<()> {
        self.validate(project)?;
        let scratch = self.open_scratch(project)?;
        let mut conflict = None;
        for path in &self.directories {
            if let Err(error) = restore_directory(project, path) {
                conflict.get_or_insert_with(|| format!("{}: {error}", path.display()));
            }
        }
        for backup in &self.backups {
            if let Err(error) = restore_file(project, &scratch, backup) {
                conflict.get_or_insert_with(|| format!("{}: {error}", backup.path.display()));
            }
        }
        if let Some(detail) = conflict {
            return Err(io::Error::other(format!(
                "writeback recovery conflict at {detail}; original backups remain in {}",
                self.scratch.display()
            )));
        }
        Ok(())
    }
}

fn open_directory(root: &Dir, path: &Path) -> io::Result<Dir> {
    let mut directory = root.try_clone()?;
    for component in path.components() {
        let name = Path::new(component.as_os_str());
        let metadata = directory.symlink_metadata(name)?;
        if !metadata.is_dir() || is_link(&metadata) {
            return Err(io::Error::other("recovery path is no longer a directory"));
        }
        directory = directory.open_dir(name)?;
    }
    Ok(directory)
}

fn restore_directory(project: &Dir, path: &Path) -> io::Result<()> {
    let parent = open_directory(project, path.parent().unwrap())?;
    let name = Path::new(path.file_name().unwrap());
    match parent.create_dir(name) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => open_directory(&parent, name).map(drop),
        Err(error) => Err(error),
    }
}

fn restore_file(project: &Dir, scratch: &Dir, backup: &Backup) -> io::Result<()> {
    let source = format!("old-{}", backup.index);
    let metadata = match scratch.symlink_metadata(&source) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    if !metadata.is_file() || is_link(&metadata) || FileId::of(&scratch.open(&source)?.into_std())? != backup.id {
        return Err(io::Error::other("the original backup was replaced"));
    }
    let parent = open_directory(project, backup.path.parent().unwrap())?;
    let name = Path::new(backup.path.file_name().unwrap());
    match scratch.hard_link(&source, &parent, name) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            let metadata = parent.symlink_metadata(name)?;
            if metadata.is_file() && !is_link(&metadata) && FileId::of(&parent.open(name)?.into_std())? == backup.id {
                return Ok(());
            }
            Err(io::Error::other("a file already exists at the original path"))
        }
        Err(error) => Err(error),
    }
}

fn sync_directory(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    File::open(path)?.sync_all()?;
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use cap_std::ambient_authority;
    use std::{sync::mpsc, thread, time::Duration};

    fn create_project(home: &Path, name: &str) -> (PathBuf, Dir) {
        let path = home.join(name);
        fs::create_dir(&path).unwrap();
        let path = path.canonicalize().unwrap();
        let dir = Dir::open_ambient_dir(&path, ambient_authority()).unwrap();
        (path, dir)
    }

    #[test]
    fn given_a_locked_project_when_another_project_requests_writeback_then_it_can_proceed() {
        let fixture = tempfile::tempdir().unwrap();
        let (root, project) = create_project(fixture.path(), "project-a");
        let (other_root, other_project) = create_project(fixture.path(), "project-b");
        let home = fixture.path();
        let held = Recovery::lock_in(&root, &project, home).unwrap();

        thread::scope(|scope| {
            let (finished, result) = mpsc::channel();
            scope.spawn(move || {
                let other = Recovery::lock_in(&other_root, &other_project, home);
                finished.send(other.map(drop)).unwrap();
            });
            let acquired_while_held = result.recv_timeout(Duration::from_secs(5));
            drop(held);
            acquired_while_held.expect("project B should acquire its lock while project A is locked").unwrap();
        });
    }

    #[test]
    fn given_a_locked_project_when_the_same_project_requests_writeback_then_it_waits_for_the_lock() {
        let fixture = tempfile::tempdir().unwrap();
        let (root, project) = create_project(fixture.path(), "project");
        let home = fixture.path();
        let held = Recovery::lock_in(&root, &project, home).unwrap();

        thread::scope(|scope| {
            let (started, attempt) = mpsc::channel();
            let (finished, result) = mpsc::channel();
            scope.spawn(move || {
                started.send(()).unwrap();
                let next = Recovery::lock_in(&root, &project, home);
                finished.send(next.map(drop)).unwrap();
            });
            let started = attempt.recv_timeout(Duration::from_secs(5));
            let early = result.recv_timeout(Duration::from_millis(100));
            drop(held);
            started.unwrap();
            assert!(matches!(early, Err(mpsc::RecvTimeoutError::Timeout)));
            result.recv_timeout(Duration::from_secs(5)).unwrap().unwrap();
        });
    }

    #[test]
    fn given_a_data_directory_inside_the_project_when_committing_then_recovery_uses_the_external_fallback() {
        use super::super::Workspace;

        let fixture = tempfile::tempdir().unwrap();
        let (root, project) = create_project(fixture.path(), "project");
        let home = root.join("custom-home");
        let fallback = fixture.path().join("platform-home");
        let recovery = Recovery::lock_preferred(&root, &project, &home, &fallback).unwrap();
        fs::write(root.join("a"), b"original").unwrap();
        let workspace = Workspace::stage(&root).unwrap();
        fs::write(workspace.path().join("a"), b"replacement").unwrap();

        workspace.commit_with(&recovery, || {}).unwrap();

        assert_eq!(fs::read(root.join("a")).unwrap(), b"replacement");
        assert_eq!(recovery.directory, fallback.canonicalize().unwrap().join("writeback-recovery"));
        assert!(!home.join("writeback-recovery").exists());
    }

    #[test]
    fn given_a_corrupt_identified_journal_when_recovery_runs_then_only_its_project_is_blocked() {
        let fixture = tempfile::tempdir().unwrap();
        let (root, project) = create_project(fixture.path(), "project-a");
        let (other_root, other_project) = create_project(fixture.path(), "project-b");
        let recovery = Recovery::lock_in(&root, &project, fixture.path()).unwrap();
        let scratch = root.join("baudet-project-pending");
        fs::create_dir(&scratch).unwrap();
        fs::write(scratch.join("old-0"), b"original").unwrap();
        let path = recovery.directory.join(format!(
            "{}baudet-project-pending.json",
            FileId::of(&project.try_clone().unwrap().into_std_file()).unwrap().journal_prefix()
        ));
        fs::write(&path, b"incomplete JSON").unwrap();
        fs::create_dir(recovery.directory.join("baudet-project-unrelated.json")).unwrap();

        recovery.recover(&other_root, &other_project).unwrap();
        let error = recovery.recover(&root, &project).unwrap_err().to_string();

        assert!(error.contains(path.to_str().unwrap()), "{error}");
        assert!(error.contains(scratch.to_str().unwrap()), "{error}");
        assert!(error.contains("Skipped 1 unreadable"), "{error}");
        assert_eq!(fs::read(scratch.join("old-0")).unwrap(), b"original");
        assert_eq!(fs::read(&path).unwrap(), b"incomplete JSON");
    }

    #[test]
    fn given_a_legacy_journal_with_an_unknown_schema_when_recovery_runs_then_its_root_is_still_identified() {
        let fixture = tempfile::tempdir().unwrap();
        let (root, project) = create_project(fixture.path(), "project-a");
        let (other_root, other_project) = create_project(fixture.path(), "project-b");
        let recovery = Recovery::lock_in(&root, &project, fixture.path()).unwrap();
        let path = recovery.directory.join("baudet-project-legacy.json");
        fs::write(&path, serde_json::to_vec(&serde_json::json!({"root": root, "root_id": "unknown"})).unwrap())
            .unwrap();

        recovery.recover(&other_root, &other_project).unwrap();
        let error = recovery.recover(&root, &project).unwrap_err().to_string();

        assert!(error.contains(path.to_str().unwrap()), "{error}");
    }

    #[test]
    fn given_an_unreadable_legacy_journal_when_its_backup_is_found_then_recovery_preserves_it_and_pauses_writeback() {
        let fixture = tempfile::tempdir().unwrap();
        let (root, project) = create_project(fixture.path(), "project-a");
        let (other_root, other_project) = create_project(fixture.path(), "project-b");
        let recovery = Recovery::lock_in(&root, &project, fixture.path()).unwrap();
        let scratch = root.join("baudet-project-legacy");
        fs::create_dir(&scratch).unwrap();
        let path = recovery.directory.join("baudet-project-legacy.json");
        fs::create_dir(&path).unwrap();

        recovery.recover(&other_root, &other_project).unwrap();
        let error = recovery.recover(&root, &project).unwrap_err().to_string();
        assert!(error.contains("journal is not a regular file"), "{error}");
        assert!(scratch.is_dir());
        assert!(path.is_dir());
    }
}
