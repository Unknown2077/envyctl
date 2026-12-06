use std::collections::HashSet;
use std::collections::hash_map::RandomState;
use std::fs::{self, DirBuilder, File, OpenOptions, Permissions};
use std::hash::{BuildHasher, Hasher};
use std::io::{ErrorKind, Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::error::{EnvyError, Result};

pub const MAX_CONFIG_FILE_BYTES: u64 = 1024 * 1024;
const TEMP_RETRY_ATTEMPTS: usize = 16;

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone)]
enum FileSnapshot {
    Missing,
    Existing { contents: Vec<u8>, mode: u32 },
    Symlink { target: PathBuf },
}

#[derive(Debug)]
pub struct FsTransaction {
    dry_run: bool,
    verbose: bool,
    seen_files: HashSet<PathBuf>,
    snapshots: Vec<(PathBuf, FileSnapshot)>,
    created_dirs: Vec<PathBuf>,
}

impl FsTransaction {
    pub(crate) fn new(dry_run: bool, verbose: bool) -> Self {
        Self {
            dry_run,
            verbose,
            seen_files: HashSet::new(),
            snapshots: Vec::new(),
            created_dirs: Vec::new(),
        }
    }

    pub fn execute<T, F>(dry_run: bool, verbose: bool, operation: F) -> Result<T>
    where
        F: FnOnce(&mut Self) -> Result<T>,
    {
        let mut tx = Self::new(dry_run, verbose);
        match operation(&mut tx) {
            Ok(value) => Ok(value),
            Err(err) => Err(tx.rollback(err)),
        }
    }

    pub fn is_dry_run(&self) -> bool {
        self.dry_run
    }

    pub fn write_file(&mut self, path: &Path, content: &str, executable: bool) -> Result<()> {
        self.write_bytes(path, content.as_bytes(), executable)
    }

    pub fn write_bytes(&mut self, path: &Path, content: &[u8], executable: bool) -> Result<()> {
        let mode: u32 = if executable { 0o755 } else { 0o644 };
        if self.dry_run {
            validate_dry_run_target(path)?;
            println!(
                "[dry-run] write {} (mode {:04o}, {} bytes)",
                path.display(),
                mode,
                content.len()
            );
            if self.verbose {
                let text = String::from_utf8_lossy(content);
                print!("{text}");
                if !text.ends_with('\n') {
                    println!();
                }
            }
            return Ok(());
        }

        self.snapshot_if_needed(path)?;
        if let Some(parent) = path.parent() {
            self.ensure_dir_all(parent)?;
        }
        atomic_write_bytes(path, content, mode)?;

        if self.verbose {
            eprintln!("INFO: Wrote {} (mode {:04o})", path.display(), mode);
            let text = String::from_utf8_lossy(content);
            print!("{text}");
            if !text.ends_with('\n') {
                println!();
            }
        }
        Ok(())
    }

    pub fn remove_file(&mut self, path: &Path) -> Result<bool> {
        if self.dry_run {
            return match fs::symlink_metadata(path) {
                Ok(meta) if meta.file_type().is_file() || meta.file_type().is_symlink() => {
                    println!("[dry-run] remove {}", path.display());
                    Ok(true)
                }
                Ok(_) => Err(EnvyError::UnsupportedFileType {
                    path: path.to_path_buf(),
                }),
                Err(source) if source.kind() == ErrorKind::NotFound => Ok(false),
                Err(source) => Err(EnvyError::Io {
                    context: "failed to inspect target path".to_owned(),
                    path: path.to_path_buf(),
                    source,
                }),
            };
        }

        if !self.seen_files.contains(path) {
            match fs::symlink_metadata(path) {
                Err(source) if source.kind() == ErrorKind::NotFound => return Ok(false),
                Ok(_) => {}
                Err(source) => {
                    return Err(EnvyError::Io {
                        context: "failed to inspect target path before removal".to_owned(),
                        path: path.to_path_buf(),
                        source,
                    });
                }
            }
        }

        self.snapshot_if_needed(path)?;
        match fs::remove_file(path) {
            Ok(()) => {
                if self.verbose {
                    eprintln!("INFO: Removed {}", path.display());
                }
                Ok(true)
            }
            Err(source) if source.kind() == ErrorKind::NotFound => Ok(false),
            Err(source) => Err(EnvyError::Io {
                context: "failed to remove file".to_owned(),
                path: path.to_path_buf(),
                source,
            }),
        }
    }

    pub(crate) fn rollback(mut self, original: EnvyError) -> EnvyError {
        if self.dry_run {
            return original;
        }

        let mut rollback_errors = Vec::new();

        for (path, snapshot) in self.snapshots.drain(..).rev() {
            let outcome = match snapshot {
                FileSnapshot::Missing => match fs::remove_file(&path) {
                    Ok(()) => Ok(()),
                    Err(source) if source.kind() == ErrorKind::NotFound => Ok(()),
                    Err(source) => Err(format!("remove {}: {source}", path.display())),
                },
                FileSnapshot::Existing { contents, mode } => {
                    if let Err(message) = ensure_parent_for_rollback(&path) {
                        rollback_errors.push(message);
                        continue;
                    }
                    atomic_write_bytes(&path, &contents, mode)
                        .map_err(|err| format!("restore {}: {err}", path.display()))
                }
                FileSnapshot::Symlink { target } => {
                    if let Err(message) = ensure_parent_for_rollback(&path) {
                        rollback_errors.push(message);
                        continue;
                    }
                    atomic_restore_symlink(&path, &target)
                        .map_err(|err| format!("restore symlink {}: {err}", path.display()))
                }
            };
            if let Err(message) = outcome {
                rollback_errors.push(message);
            }
        }

        for dir in self.created_dirs.drain(..).rev() {
            match fs::remove_dir(&dir) {
                Ok(()) => {}
                Err(source)
                    if matches!(
                        source.kind(),
                        ErrorKind::NotFound | ErrorKind::DirectoryNotEmpty
                    ) => {}
                Err(source) => {
                    rollback_errors.push(format!("remove created dir {}: {source}", dir.display()));
                }
            }
        }

        if rollback_errors.is_empty() {
            eprintln!("WARN: Rolled back filesystem changes after error");
            original
        } else {
            EnvyError::RollbackFailed {
                original: Box::new(original),
                rollback_errors,
            }
        }
    }

    fn snapshot_if_needed(&mut self, path: &Path) -> Result<()> {
        if self.seen_files.contains(path) {
            return Ok(());
        }

        let snapshot = match fs::symlink_metadata(path) {
            Ok(meta) if meta.file_type().is_symlink() => {
                let target = fs::read_link(path).map_err(|source| EnvyError::Io {
                    context: "failed to read existing symlink target".to_owned(),
                    path: path.to_path_buf(),
                    source,
                })?;
                FileSnapshot::Symlink { target }
            }
            Ok(meta) if meta.file_type().is_file() => {
                let Some((contents, mode)) = read_regular_file_with_mode(path)? else {
                    // File vanished between symlink_metadata and open.
                    self.seen_files.insert(path.to_path_buf());
                    self.snapshots
                        .push((path.to_path_buf(), FileSnapshot::Missing));
                    return Ok(());
                };
                FileSnapshot::Existing { contents, mode }
            }
            Ok(_) => {
                return Err(EnvyError::UnsupportedFileType {
                    path: path.to_path_buf(),
                });
            }
            Err(source) if source.kind() == ErrorKind::NotFound => FileSnapshot::Missing,
            Err(source) => {
                return Err(EnvyError::Io {
                    context: "failed to inspect target path before modification".to_owned(),
                    path: path.to_path_buf(),
                    source,
                });
            }
        };

        self.seen_files.insert(path.to_path_buf());
        self.snapshots.push((path.to_path_buf(), snapshot));
        Ok(())
    }

    fn ensure_dir_all(&mut self, dir: &Path) -> Result<()> {
        if dir.as_os_str().is_empty() {
            return Ok(());
        }
        if dir.is_dir() {
            return Ok(());
        }

        let mut missing_chain = Vec::new();
        let mut cursor = dir.to_path_buf();
        loop {
            match fs::symlink_metadata(&cursor) {
                Ok(_) => {
                    if !cursor.is_dir() {
                        return Err(EnvyError::UnsupportedFileType { path: cursor });
                    }
                    break;
                }
                Err(source) if source.kind() == ErrorKind::NotFound => {
                    missing_chain.push(cursor.clone());
                    match cursor.parent() {
                        Some(parent) if !parent.as_os_str().is_empty() => {
                            cursor = parent.to_path_buf();
                        }
                        _ => break,
                    }
                }
                Err(source) => {
                    return Err(EnvyError::Io {
                        context: "failed to inspect parent directory".to_owned(),
                        path: cursor,
                        source,
                    });
                }
            }
        }

        for to_create in missing_chain.into_iter().rev() {
            match DirBuilder::new().mode(0o755).create(&to_create) {
                Ok(()) => {
                    self.created_dirs.push(to_create.clone());
                    fs::set_permissions(&to_create, Permissions::from_mode(0o755)).map_err(
                        |source| EnvyError::Io {
                            context: "failed to set permissions on created directory".to_owned(),
                            path: to_create,
                            source,
                        },
                    )?;
                }
                Err(source) if source.kind() == ErrorKind::AlreadyExists => {
                    if !to_create.is_dir() {
                        return Err(EnvyError::UnsupportedFileType { path: to_create });
                    }
                }
                Err(source) => {
                    return Err(EnvyError::Io {
                        context: "failed to create parent directory".to_owned(),
                        path: to_create,
                        source,
                    });
                }
            }
        }
        Ok(())
    }
}

fn validate_dry_run_target(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_file() || meta.file_type().is_symlink() => Ok(()),
        Ok(_) => Err(EnvyError::UnsupportedFileType {
            path: path.to_path_buf(),
        }),
        Err(source) if source.kind() == ErrorKind::NotFound => Ok(()),
        Err(source) => Err(EnvyError::Io {
            context: "failed to inspect target path".to_owned(),
            path: path.to_path_buf(),
            source,
        }),
    }
}

pub fn read_regular_file_bounded(path: &Path) -> Result<Option<Vec<u8>>> {
    Ok(read_regular_file_with_mode(path)?.map(|(contents, _)| contents))
}

pub fn read_file_following_symlinks_bounded(path: &Path) -> Result<Option<Vec<u8>>> {
    read_bounded_internal(path, false).map(|opt| opt.map(|(contents, _)| contents))
}

fn read_regular_file_with_mode(path: &Path) -> Result<Option<(Vec<u8>, u32)>> {
    read_bounded_internal(path, true)
}

fn read_bounded_internal(path: &Path, no_follow: bool) -> Result<Option<(Vec<u8>, u32)>> {
    let mut flags = libc::O_NONBLOCK;
    if no_follow {
        flags |= libc::O_NOFOLLOW;
    }

    let file = match OpenOptions::new().read(true).custom_flags(flags).open(path) {
        Ok(file) => file,
        Err(source) if source.kind() == ErrorKind::NotFound => return Ok(None),
        Err(source) if no_follow && source.raw_os_error() == Some(libc::ELOOP) => {
            return Err(EnvyError::UnsupportedFileType {
                path: path.to_path_buf(),
            });
        }
        Err(source) => {
            return Err(EnvyError::Io {
                context: "failed to open file".to_owned(),
                path: path.to_path_buf(),
                source,
            });
        }
    };

    let metadata = file.metadata().map_err(|source| EnvyError::Io {
        context: "failed to inspect opened file".to_owned(),
        path: path.to_path_buf(),
        source,
    })?;
    if !metadata.file_type().is_file() {
        return Err(EnvyError::UnsupportedFileType {
            path: path.to_path_buf(),
        });
    }
    if metadata.len() > MAX_CONFIG_FILE_BYTES {
        return Err(EnvyError::FileTooLarge {
            path: path.to_path_buf(),
            max_bytes: MAX_CONFIG_FILE_BYTES,
        });
    }

    let mut buffer = Vec::new();
    file.take(MAX_CONFIG_FILE_BYTES + 1)
        .read_to_end(&mut buffer)
        .map_err(|source| EnvyError::Io {
            context: "failed to read file".to_owned(),
            path: path.to_path_buf(),
            source,
        })?;
    if buffer.len() as u64 > MAX_CONFIG_FILE_BYTES {
        return Err(EnvyError::FileTooLarge {
            path: path.to_path_buf(),
            max_bytes: MAX_CONFIG_FILE_BYTES,
        });
    }

    // Explicitly strip setuid/setgid/sticky bits so rollback never escalates ownership/modes.
    let mode = metadata.permissions().mode() & 0o0777;
    Ok(Some((buffer, mode)))
}

fn ensure_parent_for_rollback(path: &Path) -> std::result::Result<(), String> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
        && let Err(source) = fs::create_dir_all(parent)
    {
        return Err(format!("recreate parent {}: {source}", parent.display()));
    }
    Ok(())
}

pub fn atomic_write_bytes(path: &Path, bytes: &[u8], mode: u32) -> Result<()> {
    let parent = match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("file");
    let safe_mode = mode & 0o0777;

    let (temp_path, mut temp_file) = create_unique_temp_file(parent, file_name, path)?;

    let write_result = (|| -> std::io::Result<()> {
        temp_file.write_all(bytes)?;
        temp_file.sync_all()?;
        temp_file.set_permissions(Permissions::from_mode(safe_mode))?;
        drop(temp_file);
        fs::rename(&temp_path, path)?;
        sync_directory_best_effort(parent);
        Ok(())
    })();

    if let Err(source) = write_result {
        let _ = fs::remove_file(&temp_path);
        return Err(EnvyError::Io {
            context: "failed to atomically write file".to_owned(),
            path: path.to_path_buf(),
            source,
        });
    }

    Ok(())
}

fn atomic_restore_symlink(path: &Path, target: &Path) -> Result<()> {
    let parent = match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("link");

    for _ in 0..TEMP_RETRY_ATTEMPTS {
        let temp_path = parent.join(format!(
            ".{file_name}.envyctl.{:016x}.tmp",
            next_random_u64()
        ));
        match symlink(target, &temp_path) {
            Ok(()) => {
                if let Err(source) = fs::rename(&temp_path, path) {
                    let _ = fs::remove_file(&temp_path);
                    return Err(EnvyError::Io {
                        context: "failed to restore symlink".to_owned(),
                        path: path.to_path_buf(),
                        source,
                    });
                }
                sync_directory_best_effort(parent);
                return Ok(());
            }
            Err(source) if source.kind() == ErrorKind::AlreadyExists => continue,
            Err(source) => {
                return Err(EnvyError::Io {
                    context: "failed to create temporary symlink".to_owned(),
                    path: path.to_path_buf(),
                    source,
                });
            }
        }
    }

    Err(EnvyError::Io {
        context: "exhausted retries creating unique temporary symlink".to_owned(),
        path: path.to_path_buf(),
        source: std::io::Error::new(ErrorKind::AlreadyExists, "temporary symlink collision"),
    })
}

fn create_unique_temp_file(
    parent: &Path,
    file_name: &str,
    target_path: &Path,
) -> Result<(PathBuf, File)> {
    for _ in 0..TEMP_RETRY_ATTEMPTS {
        let temp_path = parent.join(format!(
            ".{file_name}.envyctl.{:016x}.tmp",
            next_random_u64()
        ));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temp_path)
        {
            Ok(file) => return Ok((temp_path, file)),
            Err(source) if source.kind() == ErrorKind::AlreadyExists => continue,
            Err(source) => {
                return Err(EnvyError::Io {
                    context: "failed to create temporary file".to_owned(),
                    path: target_path.to_path_buf(),
                    source,
                });
            }
        }
    }

    Err(EnvyError::Io {
        context: "exhausted retries creating unique temporary file".to_owned(),
        path: target_path.to_path_buf(),
        source: std::io::Error::new(ErrorKind::AlreadyExists, "temporary file collision"),
    })
}

fn next_random_u64() -> u64 {
    if let Ok(mut urandom) = File::open("/dev/urandom") {
        let mut bytes = [0u8; 8];
        if urandom.read_exact(&mut bytes).is_ok() {
            return u64::from_ne_bytes(bytes);
        }
    }

    let mut hasher = RandomState::new().build_hasher();
    hasher.write_u32(std::process::id());
    hasher.write_u64(TEMP_COUNTER.fetch_add(1, Ordering::Relaxed));
    if let Ok(duration) = SystemTime::now().duration_since(UNIX_EPOCH) {
        hasher.write_u128(duration.as_nanos());
    }
    hasher.finish()
}

fn sync_directory_best_effort(dir: &Path) {
    if let Ok(handle) = File::open(dir) {
        let _ = handle.sync_all();
    }
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;

    #[test]
    fn transaction_rollback_restores_modified_removed_and_created_files() {
        let temp = TempDir::new().unwrap();
        let existing_file = temp.path().join("etc/existing.conf");
        let deleted_file = temp.path().join("etc/deleted.conf");
        let created_file = temp.path().join("etc/newdir/created.conf");

        fs::create_dir_all(existing_file.parent().unwrap()).unwrap();
        fs::write(&existing_file, "original-content\n").unwrap();
        fs::set_permissions(&existing_file, Permissions::from_mode(0o640)).unwrap();
        fs::write(&deleted_file, "must-survive\n").unwrap();

        let mut tx = FsTransaction::new(false, false);
        tx.write_file(&existing_file, "modified-content\n", true)
            .unwrap();
        tx.remove_file(&deleted_file).unwrap();
        tx.write_file(&created_file, "brand-new\n", false).unwrap();

        assert_eq!(
            fs::read_to_string(&existing_file).unwrap(),
            "modified-content\n"
        );
        assert!(!deleted_file.exists());
        assert!(created_file.exists());
        assert_eq!(
            fs::metadata(temp.path().join("etc/newdir"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o755
        );

        let returned_err = tx.rollback(EnvyError::NvidiaGpuNotFound);
        assert!(matches!(returned_err, EnvyError::NvidiaGpuNotFound));

        assert_eq!(
            fs::read_to_string(&existing_file).unwrap(),
            "original-content\n"
        );
        assert_eq!(
            fs::metadata(&existing_file).unwrap().permissions().mode() & 0o777,
            0o640
        );
        assert_eq!(fs::read_to_string(&deleted_file).unwrap(), "must-survive\n");
        assert!(!created_file.exists());
        assert!(!temp.path().join("etc/newdir").exists());
    }

    #[test]
    fn transaction_preserves_symlinks_and_dangling_symlinks_on_rollback() {
        let temp = TempDir::new().unwrap();
        let real_target = temp.path().join("real.conf");
        fs::write(&real_target, "real-data\n").unwrap();

        let valid_link = temp.path().join("etc/valid-link.conf");
        let dangling_link = temp.path().join("etc/dangling-link.conf");
        fs::create_dir_all(valid_link.parent().unwrap()).unwrap();
        symlink(&real_target, &valid_link).unwrap();
        symlink(Path::new("/nonexistent/target"), &dangling_link).unwrap();

        // Dry-run must see dangling symlinks as removable.
        let dry_removed =
            FsTransaction::execute(true, false, |tx| tx.remove_file(&dangling_link)).unwrap();
        assert!(dry_removed);
        assert!(fs::symlink_metadata(&dangling_link).is_ok());

        // Real transaction modifies valid link and removes dangling link, then rolls back.
        let mut tx = FsTransaction::new(false, false);
        tx.write_file(&valid_link, "replaced\n", false).unwrap();
        assert!(tx.remove_file(&dangling_link).unwrap());
        assert!(
            !fs::symlink_metadata(&valid_link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert!(fs::symlink_metadata(&dangling_link).is_err());

        let _ = tx.rollback(EnvyError::NvidiaGpuNotFound);

        assert!(
            fs::symlink_metadata(&valid_link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(fs::read_link(&valid_link).unwrap(), real_target);
        assert_eq!(fs::read_to_string(&real_target).unwrap(), "real-data\n");

        assert!(
            fs::symlink_metadata(&dangling_link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(
            fs::read_link(&dangling_link).unwrap(),
            Path::new("/nonexistent/target")
        );
    }

    #[test]
    fn bounded_no_follow_reader_rejects_symlinks() {
        let temp = TempDir::new().unwrap();
        let target = temp.path().join("secret.txt");
        let link = temp.path().join("link.txt");
        fs::write(&target, "secret").unwrap();
        symlink(&target, &link).unwrap();

        assert!(matches!(
            read_regular_file_bounded(&link),
            Err(EnvyError::UnsupportedFileType { .. })
        ));
        assert_eq!(
            read_file_following_symlinks_bounded(&link).unwrap(),
            Some(b"secret".to_vec())
        );
    }

    #[test]
    fn rollback_reports_errors_when_parent_becomes_unwritable() {
        let temp = TempDir::new().unwrap();
        let dir = temp.path().join("locked");
        let file = dir.join("config.conf");
        fs::create_dir_all(&dir).unwrap();
        fs::write(&file, "before\n").unwrap();

        let mut tx = FsTransaction::new(false, false);
        tx.write_file(&file, "after\n", false).unwrap();
        fs::set_permissions(&dir, Permissions::from_mode(0o555)).unwrap();

        let err = tx.rollback(EnvyError::NvidiaGpuNotFound);
        fs::set_permissions(&dir, Permissions::from_mode(0o755)).unwrap();

        assert!(matches!(err, EnvyError::RollbackFailed { .. }));
    }

    #[test]
    fn dry_run_makes_no_filesystem_changes_and_rejects_directories() {
        let temp = TempDir::new().unwrap();
        let target = temp.path().join("etc/modprobe.d/nvidia.conf");
        FsTransaction::execute(true, false, |tx| tx.write_file(&target, "test\n", false)).unwrap();
        assert!(!target.exists());

        let dir_target = temp.path().join("a-dir");
        fs::create_dir_all(&dir_target).unwrap();
        assert!(matches!(
            FsTransaction::execute(true, false, |tx| tx.write_file(&dir_target, "x", false)),
            Err(EnvyError::UnsupportedFileType { .. })
        ));
        assert!(matches!(
            FsTransaction::execute(true, false, |tx| tx.remove_file(&dir_target)),
            Err(EnvyError::UnsupportedFileType { .. })
        ));
    }

    #[test]
    fn ensure_dir_all_handles_non_existent_relative_paths_and_remove_missing_does_not_snapshot() {
        let temp = TempDir::new().unwrap();
        let nested_rel = Path::new("rel-subdir/nested/file.conf");

        // Exercise ensure_dir_all directly on a non-existent relative chain inside TempDir.
        let full_target = temp.path().join(nested_rel);
        let mut tx = FsTransaction::new(false, false);
        assert!(!tx.remove_file(&full_target).unwrap());
        // Missing remove must not register a Missing snapshot.
        assert!(!tx.seen_files.contains(&full_target));

        struct CwdGuard(PathBuf);
        impl Drop for CwdGuard {
            fn drop(&mut self) {
                let _ = std::env::set_current_dir(&self.0);
            }
        }
        let _guard = CwdGuard(std::env::current_dir().unwrap());
        std::env::set_current_dir(temp.path()).unwrap();
        FsTransaction::execute(false, false, |inner| {
            inner.write_file(nested_rel, "ok\n", false)
        })
        .unwrap();
        assert_eq!(fs::read_to_string(&full_target).unwrap(), "ok\n");
    }
}
