use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::fs;
use std::io::{self, Read, Write};

use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use systemless::systems::macintosh::runner::{
    FixtureRunner, VfsFileSnapshot, VfsFileStat, VfsFileSummary,
};

const SAVE_SCAN_FRAME_INTERVAL: u8 = 30;
const METADATA_FILE: &str = "metadata.json";
const DATA_FORK_FILE: &str = "data.fork";
const RESOURCE_FORK_FILE: &str = "resource.fork";
/// The metadata while it is still being written (see `save_write_steps`).
const METADATA_PARTIAL_FILE: &str = "metadata.json.partial";
/// Held while one save's files are replaced (`write_save_dir`).
const WRITE_LOCK_FILE: &str = "write.lock";

#[derive(Debug)]
pub struct DesktopSaveStore {
    root: PathBuf,
    archive_vfs_stats: HashMap<String, VfsFileStat>,
    extra_save_paths: HashSet<String>,
    _session_lock: Option<fs::File>,
    last_vfs_fingerprints: HashMap<String, SaveFingerprint>,
    persisted_save_paths: HashSet<String>,
    save_scan_frame: u8,
}

#[derive(Default)]
pub(super) struct SaveFlush {
    pub files_written: usize,
    pub failures: usize,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct SaveFingerprint {
    data_len: usize,
    resource_len: usize,
    data_hash: u64,
    resource_hash: u64,
    file_type: u32,
    creator: u32,
    finder_flags: u16,
    modified_date: u32,
}

impl From<&VfsFileSummary> for SaveFingerprint {
    fn from(summary: &VfsFileSummary) -> Self {
        Self {
            data_len: summary.data_len,
            resource_len: summary.resource_len,
            data_hash: summary.data_hash,
            resource_hash: summary.resource_hash,
            file_type: summary.file_type,
            creator: summary.creator,
            finder_flags: summary.finder_flags,
            modified_date: summary.modified_date,
        }
    }
}

impl From<&VfsFileSnapshot> for SaveFingerprint {
    fn from(snapshot: &VfsFileSnapshot) -> Self {
        Self {
            data_len: snapshot.data_fork.len(),
            resource_len: snapshot.resource_fork.len(),
            data_hash: save_fork_hash(&snapshot.data_fork),
            resource_hash: save_fork_hash(&snapshot.resource_fork),
            file_type: snapshot.file_type,
            creator: snapshot.creator,
            finder_flags: snapshot.finder_flags,
            modified_date: snapshot.modified_date,
        }
    }
}

#[derive(Debug, Deserialize, Serialize)]
struct StoredSaveMetadata {
    version: u8,
    path: String,
    file_type: u32,
    creator: u32,
    finder_flags: u16,
    created_date: u32,
    modified_date: u32,
}

/// One-shot diagnostic export. Unlike the desktop store, this never discovers,
/// imports, migrates or updates a user's existing save directory.
pub(super) struct PlaySaveExport {
    baseline: HashMap<String, VfsFileSummary>,
}

#[derive(Debug, Serialize)]
pub(super) struct PlaySaveExportReport {
    pub directory: &'static str,
    pub changed_files: usize,
    pub deleted_files: usize,
}

#[derive(Serialize)]
struct PlaySaveExportFile {
    path: String,
    data_sha256: String,
    resource_sha256: String,
}

#[derive(Serialize)]
struct PlaySaveExportManifest {
    schema: &'static str,
    files: Vec<PlaySaveExportFile>,
    deleted_files: Vec<String>,
}

impl PlaySaveExport {
    pub fn new(runner: &mut FixtureRunner) -> Self {
        Self {
            baseline: Self::summaries(runner),
        }
    }

    fn summaries(runner: &mut FixtureRunner) -> HashMap<String, VfsFileSummary> {
        runner
            .vfs_file_summaries_where(is_user_save_path)
            .into_iter()
            .map(|file| (file.path.clone(), file))
            .collect()
    }

    pub fn write(
        &self,
        output: &Path,
        runner: &mut FixtureRunner,
    ) -> io::Result<PlaySaveExportReport> {
        let root = output.join("save-files");
        // An interrupted/previous export is evidence, never an overwrite target.
        fs::create_dir(&root)?;
        let files_root = root.join("files");
        fs::create_dir(&files_root)?;
        let store = DesktopSaveStore::at_root(files_root, HashMap::new());
        let current = Self::summaries(runner);
        let mut files = Vec::new();
        for (path, summary) in &current {
            // Include fork hashes and both dates: same-length writes can retain
            // the original timestamp in a deterministic guest session.
            if self.baseline.get(path) == Some(summary) {
                continue;
            }
            let file = runner.vfs_file_snapshot(path).ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    "VFS file disappeared during export",
                )
            })?;
            store.persist_save_file(&file)?;
            files.push(PlaySaveExportFile {
                path: path.clone(),
                data_sha256: format!("{:x}", Sha256::digest(&file.data_fork)),
                resource_sha256: format!("{:x}", Sha256::digest(&file.resource_fork)),
            });
        }
        files.sort_by(|a, b| a.path.cmp(&b.path));
        let mut deleted_files: Vec<_> = self
            .baseline
            .keys()
            .filter(|path| !current.contains_key(*path))
            .cloned()
            .collect();
        deleted_files.sort();
        let report = PlaySaveExportReport {
            directory: "save-files",
            changed_files: files.len(),
            deleted_files: deleted_files.len(),
        };
        let manifest = PlaySaveExportManifest {
            schema: "systemless-play-save-export-v1",
            files,
            deleted_files,
        };
        // Written last; missing/invalid manifest means the export is incomplete.
        let bytes = serde_json::to_vec_pretty(&manifest)
            .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
        fs::write(root.join("manifest.json"), bytes)?;
        Ok(report)
    }
}

impl DesktopSaveStore {
    pub fn root_for_game_path(game_path: &Path) -> io::Result<PathBuf> {
        Ok(application_data_dir()?
            .join("saves")
            .join(archive_digest(game_path)?))
    }

    pub fn for_loaded_archive(game_path: &Path, runner: &mut FixtureRunner) -> io::Result<Self> {
        Self::for_loaded_archive_in(game_path, &application_data_dir()?, runner)
    }

    pub(super) fn for_game_config(
        game_path: &Path,
        runner: &mut FixtureRunner,
        root: Option<&Path>,
        extra_save_paths: &[String],
    ) -> io::Result<Self> {
        let mut store = if let Some(root) = root {
            fs::create_dir_all(root)?;
            let root = fs::canonicalize(root)?;
            let lock = Self::lock_explicit_root(&root)?;
            let mut store = Self::at_root(root, vfs_stats(runner));
            store._session_lock = Some(lock);
            store
        } else {
            Self::for_loaded_archive(game_path, runner)?
        };
        store.extra_save_paths = extra_save_paths.iter()
            .map(|path| path.trim_matches('/').to_ascii_lowercase()).collect();
        Ok(store)
    }

    fn lock_explicit_root(root: &Path) -> io::Result<fs::File> {
        let lock = fs::OpenOptions::new()
            .create(true).truncate(false).write(true)
            .open(root.join(".systemless-session.lock"))?;
        lock.try_lock().map_err(|error| io::Error::other(format!(
            "cannot lock save root {}: {error}", root.display()
        )))?;
        Ok(lock)
    }

    pub(super) fn reset_explicit_root(root: &Path) -> io::Result<usize> {
        if !root.try_exists()? {
            return Ok(0);
        }
        let _lock = Self::lock_explicit_root(root)?;
        reset_preferences_in_root(root)
    }

    pub(super) fn for_loaded_archive_in(
        game_path: &Path,
        data_dir: &Path,
        runner: &mut FixtureRunner,
    ) -> io::Result<Self> {
        Ok(Self::at_root(
            prepare_store(game_path, data_dir, None)?,
            vfs_stats(runner),
        ))
    }

    fn at_root(root: PathBuf, archive_vfs_stats: HashMap<String, VfsFileStat>) -> Self {
        Self {
            root,
            archive_vfs_stats,
            extra_save_paths: HashSet::new(),
            _session_lock: None,
            last_vfs_fingerprints: HashMap::new(),
            persisted_save_paths: HashSet::new(),
            save_scan_frame: 0,
        }
    }

    /// Locate and prepare the store without launching a guest. An explicit
    /// import fails on conflicting guest paths and never alters its source.
    pub fn locate(game_path: &Path, import: Option<&Path>) -> io::Result<PathBuf> {
        prepare_store(game_path, &application_data_dir()?, import)
    }

    /// Delete persisted preferences after migrating any discoverable legacy
    /// store, so the next launch cannot reintroduce the old preferences.
    pub fn reset_preferences(game_path: &Path) -> io::Result<usize> {
        reset_preferences_in_root(&Self::locate(game_path, None)?)
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn load_saved_files(&mut self) -> Vec<VfsFileSnapshot> {
        let files = match load_saved_files_matching(&self.root, |path| {
            is_save_path(path, &self.extra_save_paths)
        }) {
            Ok(files) => files,
            Err(err) => {
                eprintln!(
                    "[SYSTEMLESS] Could not load desktop saves from {}: {}",
                    self.root.display(),
                    err
                );
                Vec::new()
            }
        };
        self.persisted_save_paths = files.iter().map(|file| file.path.clone()).collect();
        self.last_vfs_fingerprints = files
            .iter()
            .map(|file| (file.path.clone(), SaveFingerprint::from(file)))
            .collect();
        files
    }

    pub fn sync_save_files(&mut self, runner: &mut FixtureRunner) {
        self.save_scan_frame = self.save_scan_frame.wrapping_add(1);
        if self.save_scan_frame % SAVE_SCAN_FRAME_INTERVAL != 0 {
            return;
        }
        self.sync_save_files_now(runner);
    }

    pub fn sync_save_files_now(&mut self, runner: &mut FixtureRunner) -> SaveFlush {
        let mut report = SaveFlush::default();
        let stats = runner.vfs_file_stats_where(|path| {
            is_save_path(path, &self.extra_save_paths)
        });
        let mut next_fingerprints = HashMap::new();
        let mut next_persisted_paths = HashSet::new();

        for stat in stats {
            if !self.persisted_save_paths.contains(&stat.path)
                && self
                    .archive_vfs_stats
                    .get(&stat.path)
                    .is_some_and(|archive| vfs_stats_match(archive, &stat))
            {
                continue;
            }

            let Some(summary) = runner.vfs_file_summary(&stat.path) else {
                continue;
            };
            let fingerprint = SaveFingerprint::from(&summary);
            next_fingerprints.insert(summary.path.clone(), fingerprint.clone());

            let Some(snapshot) = runner.vfs_file_snapshot(&summary.path) else {
                continue;
            };
            if self.last_vfs_fingerprints.get(&summary.path) != Some(&fingerprint)
                || !self.persisted_save_paths.contains(&summary.path)
            {
                match self.persist_save_file(&snapshot) {
                    Ok(()) => {
                        report.files_written += 1;
                        eprintln!(
                            "[SYSTEMLESS] Saved desktop file: {}",
                            self.save_dir_for_vfs_path(&snapshot.path).display()
                        );
                        next_persisted_paths.insert(summary.path.clone());
                    }
                    Err(err) => {
                        report.failures += 1;
                        eprintln!(
                            "[SYSTEMLESS] Could not persist desktop save {}: {}",
                            snapshot.path, err
                        );
                        next_fingerprints.remove(&summary.path);
                        if self.persisted_save_paths.contains(&summary.path) {
                            next_persisted_paths.insert(summary.path.clone());
                        }
                    }
                }
            } else {
                next_persisted_paths.insert(summary.path.clone());
            }
        }

        let stale_paths = self
            .persisted_save_paths
            .difference(&next_persisted_paths)
            .cloned()
            .collect::<Vec<_>>();
        for path in stale_paths {
            if let Err(err) = self.delete_save_file(&path) {
                report.failures += 1;
                eprintln!(
                    "[SYSTEMLESS] Could not remove desktop save {}: {}",
                    path, err
                );
                next_fingerprints.remove(&path);
                next_persisted_paths.insert(path.clone());
            }
        }

        self.persisted_save_paths = next_persisted_paths;
        self.last_vfs_fingerprints = next_fingerprints;
        report
    }

    fn persist_save_file(&self, file: &VfsFileSnapshot) -> io::Result<()> {
        write_save_dir(
            &self.save_dir_for_vfs_path(&file.path),
            &file.data_fork,
            &file.resource_fork,
            &save_metadata_bytes(file)?,
        )
    }

    fn delete_save_file(&self, path: &str) -> io::Result<()> {
        remove_save_dir(&self.save_dir_for_vfs_path(path))
    }

    fn save_dir_for_vfs_path(&self, path: &str) -> PathBuf {
        let mut dir = self.root.clone();
        let mut added = false;
        for component in path.trim_matches('/').split('/') {
            if component.is_empty() {
                continue;
            }
            // Store metadata and the macOS viewport cache occupy root files.
            // Escape their guest names injectively: a literal '%' already
            // escapes to '%25', so it cannot alias this reserved spelling.
            // Include trailing-dot/space spellings that Windows may normalize.
            if !added
                && matches!(
                    component
                        .trim_end_matches(|ch| ch == '.' || ch == ' ')
                        .to_ascii_lowercase()
                        .as_str(),
                    "manifest.json" | "viewport.json"
                )
            {
                dir.push(percent_encode_all(component.as_bytes()));
            } else {
                dir.push(encode_host_component(component));
            }
            added = true;
        }
        if !added {
            dir.push("%00");
        }
        dir
    }
}

fn save_metadata_bytes(file: &VfsFileSnapshot) -> io::Result<Vec<u8>> {
    let metadata = StoredSaveMetadata {
        version: 1,
        path: file.path.clone(),
        file_type: file.file_type,
        creator: file.creator,
        finder_flags: file.finder_flags,
        created_date: file.created_date,
        modified_date: file.modified_date,
    };
    serde_json::to_vec_pretty(&metadata).map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))
}

/// `name` staged beside its live file while a save is replaced.
fn staged(name: &str) -> String {
    format!("{name}.new")
}

/// One step of replacing a save's files; see `save_write_steps`.
enum SaveWriteStep<'a> {
    /// Write these bytes to the named file and flush them to disk.
    Write(String, &'a [u8]),
    /// Rename the first file over the second.
    Rename(String, String),
}

/// The steps that replace one save (both forks and its metadata), in order,
/// so that a reader finds the old set or the new one, never a mix, wherever
/// the write stops: a full disk, a crash or a power cut. Every part is first
/// written to a staged file and flushed. Renaming the finished metadata to
/// `metadata.json.new` (the fourth step) commits the set: before it a reader
/// ignores the staged parts, from it on a reader takes the staged parts in
/// preference to the live ones (`read_saved_file`). The renames into place
/// that follow, metadata last, only tidy up, and the next write finishes
/// them if they were cut short (`settle_save_dir`).
fn save_write_steps<'a>(
    data_fork: &'a [u8],
    resource_fork: &'a [u8],
    metadata: &'a [u8],
) -> [SaveWriteStep<'a>; 7] {
    use SaveWriteStep::{Rename, Write};
    [
        Write(staged(DATA_FORK_FILE), data_fork),
        Write(staged(RESOURCE_FORK_FILE), resource_fork),
        Write(METADATA_PARTIAL_FILE.into(), metadata),
        Rename(METADATA_PARTIAL_FILE.into(), staged(METADATA_FILE)),
        Rename(staged(DATA_FORK_FILE), DATA_FORK_FILE.into()),
        Rename(staged(RESOURCE_FORK_FILE), RESOURCE_FORK_FILE.into()),
        Rename(staged(METADATA_FILE), METADATA_FILE.into()),
    ]
}

fn apply_save_write_step(dir: &Path, step: &SaveWriteStep) -> io::Result<()> {
    match step {
        SaveWriteStep::Write(name, bytes) => {
            let mut file = fs::File::create(dir.join(name))?;
            file.write_all(bytes)?;
            file.sync_all()
        }
        SaveWriteStep::Rename(from, to) => {
            fs::rename(dir.join(from), dir.join(to))?;
            sync_dir(dir);
            Ok(())
        }
    }
}

fn write_save_dir(dir: &Path, data_fork: &[u8], resource_fork: &[u8], metadata: &[u8]) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    let _lock = lock_save_dir(dir, LockMode::Exclusive)?;
    settle_save_dir(dir)?;
    for step in save_write_steps(data_fork, resource_fork, metadata) {
        apply_save_write_step(dir, &step)?;
    }
    Ok(())
}

/// How a save's lock is held: shared by readers, exclusive for a writer or a delete.
#[derive(Clone, Copy, PartialEq)]
enum LockMode {
    /// A reader of this instance's own store. A save written before locks
    /// has no lock file yet: the reader makes it, so a writer that comes
    /// after waits for the read.
    Shared,
    /// A reader of a store being imported, which a read must never alter:
    /// without a lock file it reads unlocked (`Ok(None)`).
    SharedIfPresent,
    Exclusive,
}

/// Take one save's lock (`WRITE_LOCK_FILE` in its directory), released when
/// the returned file is dropped.
///
/// A default save folder has no session lock, so two instances of one archive
/// can read, replace and delete the same save at once, and the staged names
/// are shared: every reader, writer and delete takes this lock, so a reader
/// never sees a set part way through a replacement or a delete. The lock file
/// is never removed, not even when its save is deleted: an instance waiting
/// on a removed file would hold a lock that a third one, opening a new file of
/// the same name, would not see.
///
/// A reader of an import source (`LockMode::SharedIfPresent`) never creates
/// the file: it opens it if it is there and reads without it if not, `Ok(None)`.
fn lock_save_dir(dir: &Path, mode: LockMode) -> io::Result<Option<fs::File>> {
    let path = dir.join(WRITE_LOCK_FILE);
    let lock = match mode {
        LockMode::Exclusive | LockMode::Shared => fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&path)?,
        LockMode::SharedIfPresent => match fs::File::open(&path) {
            Ok(lock) => lock,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(err),
        },
    };
    match mode {
        LockMode::Shared | LockMode::SharedIfPresent => lock.lock_shared()?,
        LockMode::Exclusive => lock.lock()?,
    }
    Ok(Some(lock))
}

/// Delete one save under its lock: the metadata first, so a reader that
/// comes after finds no save rather than a set with its forks gone, then the
/// rest. The directory and its lock file stay (`lock_save_dir`); the next
/// save of the same name reuses them, and a directory that holds only a lock
/// file is not a save (`collect_save_dirs`).
fn remove_save_dir(dir: &Path) -> io::Result<()> {
    if !dir.is_dir() {
        return Ok(());
    }
    let _lock = match lock_save_dir(dir, LockMode::Exclusive) {
        Ok(lock) => lock,
        // The directory went between the check and the lock: nothing is left to delete.
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(err),
    };
    let names = [
        staged(METADATA_FILE),
        METADATA_FILE.into(),
        METADATA_PARTIAL_FILE.into(),
        staged(DATA_FORK_FILE),
        DATA_FORK_FILE.into(),
        staged(RESOURCE_FORK_FILE),
        RESOURCE_FORK_FILE.into(),
    ];
    for name in names {
        match fs::remove_file(dir.join(name)) {
            Err(err) if err.kind() != io::ErrorKind::NotFound => return Err(err),
            _ => {}
        }
    }
    sync_dir(dir);
    Ok(())
}

/// Leave one set in a directory where a write stopped part way: finish a
/// committed write (its staged parts renamed into place, metadata last), and
/// drop whatever is left of one that was not committed.
fn settle_save_dir(dir: &Path) -> io::Result<()> {
    let ignore_missing = |result: io::Result<()>| match result {
        Err(err) if err.kind() != io::ErrorKind::NotFound => Err(err),
        _ => Ok(()),
    };
    if dir.join(staged(METADATA_FILE)).is_file() {
        for name in [DATA_FORK_FILE, RESOURCE_FORK_FILE, METADATA_FILE] {
            ignore_missing(fs::rename(dir.join(staged(name)), dir.join(name)))?;
        }
        sync_dir(dir);
    }
    for name in [staged(DATA_FORK_FILE), staged(RESOURCE_FORK_FILE), METADATA_PARTIAL_FILE.into()] {
        ignore_missing(fs::remove_file(dir.join(name)))?;
    }
    Ok(())
}

/// Make the directory's renames durable where the platform allows it. Windows
/// cannot open a directory as a file, and NTFS journals the rename itself.
fn sync_dir(dir: &Path) {
    #[cfg(unix)]
    if let Ok(dir) = fs::File::open(dir) {
        let _ = dir.sync_all();
    }
    #[cfg(not(unix))]
    let _ = dir;
}

fn reset_preferences_in_root(root: &Path) -> io::Result<usize> {
    let mut removed = 0;
    for system in matching_child_dirs(root, "system folder")? {
        for prefs in matching_child_dirs(&system, "preferences")? {
            // Each save goes as a delete does, under its own lock, keeping its
            // directory and lock file (`lock_save_dir`): another instance may
            // hold or wait on that lock.
            let mut saves = Vec::new();
            collect_save_dirs(&prefs, &mut saves)?;
            for dir in &saves {
                remove_save_dir(dir)?;
            }
            if !saves.is_empty() {
                removed += 1;
            }
        }
    }
    Ok(removed)
}

#[derive(Debug, Deserialize, Serialize)]
struct StoreManifest {
    version: u8,
    sha256: String,
    display_name: String,
    source_paths: Vec<String>,
    imports: Vec<StoreImport>,
}

#[derive(Debug, Deserialize, Serialize)]
struct StoreImport {
    source: String,
    sha256: Option<String>,
}

fn application_data_dir() -> io::Result<PathBuf> {
    // Native per-user data locations; an unavailable home is an error rather
    // than permission to write private state beside an archive or in cwd.
    let absolute_env = |name| {
        std::env::var_os(name)
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
    };
    #[cfg(target_os = "windows")]
    let root = absolute_env("LOCALAPPDATA").map(|p| p.join("Systemless"));
    #[cfg(target_os = "macos")]
    let root = absolute_env("HOME").map(|p| p.join("Library/Application Support/Systemless"));
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    let root = absolute_env("XDG_DATA_HOME")
        .map(|p| p.join("systemless"))
        .or_else(|| absolute_env("HOME").map(|p| p.join(".local/share/systemless")));
    root.ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            "per-user application-data directory is unavailable",
        )
    })
}

fn archive_digest(game_path: &Path) -> io::Result<String> {
    let mut file = fs::File::open(game_path)?;
    let mut hash = Sha256::new();
    let mut bytes = [0; 64 * 1024];
    loop {
        let len = file.read(&mut bytes)?;
        if len == 0 {
            break;
        }
        hash.update(&bytes[..len]);
    }
    Ok(format!("{:x}", hash.finalize()))
}

fn manifest_bytes(manifest: &StoreManifest) -> io::Result<Vec<u8>> {
    serde_json::to_vec_pretty(manifest)
        .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))
}

fn read_manifest(root: &Path) -> io::Result<StoreManifest> {
    let manifest: StoreManifest = serde_json::from_slice(&fs::read(root.join("manifest.json"))?)
        .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
    if manifest.version != 1 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "unsupported save-store manifest version",
        ));
    }
    Ok(manifest)
}

fn strict_snapshots(store_dir: &Path, mode: LockMode) -> io::Result<Vec<VfsFileSnapshot>> {
    let mut dirs = Vec::new();
    collect_save_dirs(store_dir, &mut dirs)?;
    dirs.sort();
    let mut files = Vec::new();
    for dir in &dirs {
        files.extend(read_save_dir(dir, mode, is_user_save_path)?);
    }
    Ok(files)
}

/// A retained legacy backup must not silently transfer state to a later
/// archive version. The first migration claims its source in the published
/// manifest; subsequent content identities require an explicit import.
fn legacy_import_already_claimed(stores: &Path, source: &Path) -> io::Result<bool> {
    let source = fs::canonicalize(source)?.to_string_lossy().into_owned();
    for entry in fs::read_dir(stores)? {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if !entry.file_type()?.is_dir()
            || name.len() != 64
            || !name.bytes().all(|byte| byte.is_ascii_hexdigit())
        {
            continue;
        }
        let path = entry.path();
        if !path.join("manifest.json").try_exists()? {
            continue;
        }
        let manifest = read_manifest(&path)?;
        if manifest
            .imports
            .iter()
            .any(|import| import.sha256.is_none() && import.source == source)
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Serialize migration/import decisions across processes. Build a complete
/// sibling directory before publishing it, so an interrupted copy cannot
/// become an authoritative, partially migrated store on the next launch.
fn prepare_store(game_path: &Path, data_dir: &Path, import: Option<&Path>) -> io::Result<PathBuf> {
    let digest = archive_digest(game_path)?;
    let stores = data_dir.join("saves");
    fs::create_dir_all(&stores)?;
    let lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(stores.join(".migration.lock"))?;
    lock.lock()?;
    let root = stores.join(&digest);
    let existed = root.try_exists()?;
    let source_path = fs::canonicalize(game_path)?.to_string_lossy().into_owned();
    let display_name = game_path
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    let mut manifest = if existed && root.join("manifest.json").try_exists()? {
        let manifest = read_manifest(&root)?;
        if manifest.sha256 != digest {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "save-store identity does not match archive",
            ));
        }
        manifest
    } else {
        StoreManifest {
            version: 1,
            sha256: digest,
            display_name: String::new(),
            source_paths: Vec::new(),
            imports: Vec::new(),
        }
    };
    manifest.display_name = display_name;
    if !manifest.source_paths.contains(&source_path) {
        manifest.source_paths.push(source_path);
    }

    let legacy = legacy_root_for_game_path(game_path);
    let source = match import {
        Some(source) => Some(source.to_path_buf()),
        None if !existed && legacy.try_exists()? => {
            if legacy_import_already_claimed(&stores, &legacy)? {
                None
            } else {
                Some(legacy)
            }
        }
        None => None,
    };
    let snapshots = if let Some(source) = source.as_deref() {
        let source = fs::canonicalize(source)?;
        if existed && source == fs::canonicalize(&root)? {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "cannot import a save store into itself",
            ));
        }
        // The source is only read: no lock file is made there.
        let incoming = strict_snapshots(&source, LockMode::SharedIfPresent)?;
        let mut names = HashSet::new();
        if existed {
            for file in strict_snapshots(&root, LockMode::Shared)? {
                names.insert(file.path.to_ascii_lowercase());
            }
        }
        for file in &incoming {
            if !names.insert(file.path.to_ascii_lowercase()) {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    format!("save import conflict: {}", file.path),
                ));
            }
        }
        // In legacy stores a guest file called manifest.json is a directory,
        // not a store manifest. Only the new format has a file at this path.
        let source_digest = if source.join("manifest.json").is_file() {
            Some(read_manifest(&source)?.sha256)
        } else {
            None
        };
        manifest.imports.push(StoreImport {
            source: source.to_string_lossy().into_owned(),
            sha256: source_digest,
        });
        incoming
    } else {
        Vec::new()
    };

    if existed {
        let live = DesktopSaveStore::at_root(root.clone(), HashMap::new());
        for snapshot in &snapshots {
            if holds_save(&live.save_dir_for_vfs_path(&snapshot.path))? {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    format!("save import destination already exists: {}", snapshot.path),
                ));
            }
        }
    }

    // A unique staging sibling also makes incomplete work easy to distinguish
    // from a live store. Never overwrite or remove an existing destination.
    let staging = stores.join(format!(
        ".staging-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    fs::create_dir(&staging)?;
    let result = (|| {
        let store = DesktopSaveStore::at_root(staging.clone(), HashMap::new());
        for (index, snapshot) in snapshots.iter().enumerate() {
            if existed {
                let isolated =
                    DesktopSaveStore::at_root(staging.join(index.to_string()), HashMap::new());
                isolated.persist_save_file(snapshot)?;
            } else {
                store.persist_save_file(snapshot)?;
            }
        }
        fs::write(staging.join("manifest.json"), manifest_bytes(&manifest)?)?;
        if existed {
            // Imports are preflighted before touching the live store. Publish
            // new file directories individually; retain existing files on errors.
            let live = DesktopSaveStore::at_root(root.clone(), HashMap::new());
            let mut published = Vec::new();
            let publish = (|| -> io::Result<()> {
                for (index, snapshot) in snapshots.iter().enumerate() {
                    let source =
                        DesktopSaveStore::at_root(staging.join(index.to_string()), HashMap::new())
                            .save_dir_for_vfs_path(&snapshot.path);
                    let target = live.save_dir_for_vfs_path(&snapshot.path);
                    if holds_save(&target)? {
                        return Err(io::Error::new(
                            io::ErrorKind::AlreadyExists,
                            format!(
                                "save import destination already exists: {}",
                                target.display()
                            ),
                        ));
                    }
                    if target.try_exists()? {
                        // A deleted save's directory, kept for its lock file
                        // (`remove_save_dir`): no rename onto it; write the
                        // save there under that lock instead.
                        live.persist_save_file(snapshot)?;
                        published.push((target, true));
                        continue;
                    }
                    if let Some(parent) = target.parent() {
                        fs::create_dir_all(parent)?;
                    }
                    fs::rename(source, &target)?;
                    published.push((target, false));
                }
                fs::rename(staging.join("manifest.json"), root.join("manifest.json"))
            })();
            if let Err(error) = publish {
                for (target, reused) in published.into_iter().rev() {
                    let undone = if reused {
                        remove_save_dir(&target)
                    } else {
                        fs::remove_dir_all(&target)
                    };
                    if let Err(rollback) = undone {
                        return Err(io::Error::other(format!(
                            "{error}; import rollback at {} failed: {rollback}",
                            target.display()
                        )));
                    }
                }
                return Err(error);
            }
        } else {
            fs::rename(&staging, &root)?;
        }
        Ok(root.clone())
    })();
    let _ = fs::remove_dir_all(&staging);
    result
}

fn vfs_stats(runner: &mut FixtureRunner) -> HashMap<String, VfsFileStat> {
    runner
        .vfs_file_stats_where(|_| true)
        .into_iter()
        .map(|stat| (stat.path.clone(), stat))
        .collect()
}

fn vfs_stats_match(left: &VfsFileStat, right: &VfsFileStat) -> bool {
    left.data_len == right.data_len
        && left.resource_len == right.resource_len
        && left.file_type == right.file_type
        && left.creator == right.creator
        && left.finder_flags == right.finder_flags
        && left.modified_date == right.modified_date
}

fn save_fork_hash(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for &byte in bytes {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

#[cfg(test)]
fn load_saved_files_from_root(root: &Path) -> io::Result<Vec<VfsFileSnapshot>> {
    load_saved_files_matching(root, is_user_save_path)
}

fn load_saved_files_matching(
    store_dir: &Path,
    include: impl Fn(&str) -> bool,
) -> io::Result<Vec<VfsFileSnapshot>> {
    if !store_dir.exists() {
        return Ok(Vec::new());
    }

    let mut save_dirs = Vec::new();
    collect_save_dirs(store_dir, &mut save_dirs)?;
    let mut files = Vec::new();
    for dir in save_dirs {
        match read_save_dir(&dir, LockMode::Shared, &include) {
            Ok(file) => files.extend(file),
            Err(err) => eprintln!(
                "[SYSTEMLESS] Skipping unreadable desktop save {}: {}",
                dir.display(),
                err
            ),
        }
    }
    files.sort_by(|left, right| {
        left.path
            .to_ascii_lowercase()
            .cmp(&right.path.to_ascii_lowercase())
    });
    Ok(files)
}

/// Every directory under `dir` that holds a save: its metadata, or a
/// committed write of it not yet moved into place. A directory left with
/// only its lock file by a delete is not one.
/// Does `dir` hold a save: committed metadata, or a staged set that commits
/// it? A directory a delete left with only its lock file does not.
fn holds_save(dir: &Path) -> io::Result<bool> {
    Ok(dir.join(METADATA_FILE).try_exists()? || dir.join(staged(METADATA_FILE)).try_exists()?)
}

fn collect_save_dirs(dir: &Path, out: &mut Vec<PathBuf>) -> io::Result<()> {
    let committed = staged(METADATA_FILE);
    let mut holds_save = false;
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let file_type = entry.file_type()?;
        if file_type.is_dir() {
            collect_save_dirs(&path, out)?;
        } else if file_type.is_file()
            && (entry.file_name() == OsStr::new(METADATA_FILE)
                || entry.file_name() == OsStr::new(&committed))
        {
            holds_save = true;
        }
    }
    if holds_save {
        out.push(dir.to_path_buf());
    }
    Ok(())
}

/// Read the save in `dir` under its shared lock (`lock_save_dir`), so a
/// writer or a delete in another instance is either finished or not begun.
/// `Ok(None)` when the save was deleted after its directory was listed.
fn read_save_dir(
    dir: &Path,
    mode: LockMode,
    include: impl FnOnce(&str) -> bool,
) -> io::Result<Option<VfsFileSnapshot>> {
    let _lock = match lock_save_dir(dir, mode) {
        Ok(lock) => lock,
        // The directory itself went after it was listed: no save.
        Err(err) if err.kind() == io::ErrorKind::NotFound && !dir.exists() => return Ok(None),
        Err(err) => return Err(err),
    };
    // A committed write not yet moved into place: its set is the current one.
    let metadata_path = [staged(METADATA_FILE), METADATA_FILE.into()]
        .into_iter()
        .map(|name| dir.join(name))
        .find(|path| path.is_file());
    match metadata_path {
        Some(path) => read_saved_file(&path, include).map(Some),
        None => Ok(None),
    }
}

/// Read one save from its metadata file; the caller holds its lock.
fn read_saved_file(
    metadata_path: &Path,
    include: impl FnOnce(&str) -> bool,
) -> io::Result<VfsFileSnapshot> {
    let metadata = fs::read(metadata_path)?;
    let metadata: StoredSaveMetadata = serde_json::from_slice(&metadata)
        .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
    if metadata.version != 1 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("unsupported save metadata version {}", metadata.version),
        ));
    }
    if !include(&metadata.path) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "stored path is not a user save path",
        ));
    }

    let dir = metadata_path.parent().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "save metadata path does not have a parent directory",
        )
    })?;

    // Metadata from a committed write that was cut short: its staged forks
    // that are not yet in place are the current ones (`save_write_steps`).
    let committed = metadata_path.file_name() == Some(OsStr::new(&staged(METADATA_FILE)));
    let read_fork = |name: &str| {
        let part = dir.join(staged(name));
        let path = if committed && part.is_file() { part } else { dir.join(name) };
        read_fork_file(&path)
    };

    Ok(VfsFileSnapshot {
        path: metadata.path,
        data_fork: read_fork(DATA_FORK_FILE)?,
        resource_fork: read_fork(RESOURCE_FORK_FILE)?,
        file_type: metadata.file_type,
        creator: metadata.creator,
        finder_flags: metadata.finder_flags,
        created_date: metadata.created_date,
        modified_date: metadata.modified_date,
    })
}

fn read_fork_file(path: &Path) -> io::Result<Vec<u8>> {
    match fs::read(path) {
        Ok(bytes) => Ok(bytes),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(err) => Err(err),
    }
}

fn legacy_root_for_game_path(game_path: &Path) -> PathBuf {
    let archive_dir = game_path
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let archive_stem = game_path
        .file_stem()
        .and_then(OsStr::to_str)
        .filter(|stem| !stem.trim().is_empty())
        .map(encode_host_component)
        .unwrap_or_else(|| "game".to_string());
    archive_dir
        .join(".systemless")
        .join("saves")
        .join(archive_stem)
}

fn is_save_path(path: &str, extra_paths: &HashSet<String>) -> bool {
    is_user_save_path(path)
        || (!extra_paths.is_empty() && extra_paths.contains(&path.trim_matches('/').to_ascii_lowercase()))
}

fn is_user_save_path(path: &str) -> bool {
    let normalized = path.trim_matches('/');
    if normalized.is_empty() {
        return false;
    }

    let lower = normalized.to_ascii_lowercase();
    if lower.starts_with("__rsrc__/")
        || lower.starts_with("system folder/temporary items/")
        || lower.starts_with("temporary items/")
        || lower.starts_with("trash/")
    {
        return false;
    }

    // System Folder preferences are persisted: some games (Deimos Rising)
    // quit after their first-run settings panel and only get further once
    // they find their preferences on the next launch.
    let name = lower.rsplit('/').next().unwrap_or(lower.as_str());
    !matches!(name, "desktop db" | "desktop df" | "thevolume")
}

// Guest paths keep the application's own casing, so match the System Folder
// and Preferences components case-insensitively like the save filter does.
fn matching_child_dirs(dir: &Path, lower_name: &str) -> io::Result<Vec<PathBuf>> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(err),
    };
    let mut out = Vec::new();
    for entry in entries {
        let entry = entry?;
        if entry.file_type()?.is_dir()
            && entry.file_name().to_string_lossy().to_ascii_lowercase() == lower_name
        {
            out.push(entry.path());
        }
    }
    Ok(out)
}

fn encode_host_component(component: &str) -> String {
    if component == "." || component == ".." {
        return percent_encode_all(component.as_bytes());
    }

    let mut encoded = String::new();
    for &byte in component.as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b' ' | b'.' | b'-' | b'_' => {
                encoded.push(byte as char)
            }
            _ => push_percent_encoded(&mut encoded, byte),
        }
    }

    if encoded.is_empty() {
        "%00".to_string()
    } else {
        encoded
    }
}

fn percent_encode_all(bytes: &[u8]) -> String {
    let mut encoded = String::new();
    for &byte in bytes {
        push_percent_encoded(&mut encoded, byte);
    }
    encoded
}

fn push_percent_encoded(out: &mut String, byte: u8) {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    out.push('%');
    out.push(HEX[(byte >> 4) as usize] as char);
    out.push(HEX[(byte & 0x0F) as usize] as char);
}

#[cfg(test)]
mod tests {
    use super::*;
    use systemless::systems::macintosh::runner::{FixtureRunner, FixtureRunnerConfig};

    fn snapshot(path: &str) -> VfsFileSnapshot {
        VfsFileSnapshot {
            path: path.to_string(),
            data_fork: vec![1, 2, 3],
            resource_fork: vec![4, 5, 6, 7],
            file_type: u32::from_be_bytes(*b"PIL "),
            creator: u32::from_be_bytes(*b"EVO!"),
            finder_flags: 0x4000,
            created_date: 123,
            modified_date: 456,
        }
    }

    #[test]
    fn legacy_root_sits_next_to_archive() {
        assert_eq!(
            legacy_root_for_game_path(Path::new("/Games/EV Override 1.0.1.sit")),
            Path::new("/Games/.systemless/saves/EV Override 1.0.1")
        );
        assert_eq!(
            legacy_root_for_game_path(Path::new("EVO.sit")),
            Path::new("./.systemless/saves/EVO")
        );
    }

    #[test]
    fn host_components_are_percent_encoded() {
        assert_eq!(encode_host_component("Pilots"), "Pilots");
        assert_eq!(encode_host_component("EV:Override%"), "EV%3AOverride%25");
        assert_eq!(encode_host_component("."), "%2E");
        assert_eq!(encode_host_component(".."), "%2E%2E");
    }

    #[test]
    fn native_snapshot_round_trips_both_forks_and_metadata() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join(".systemless/saves/EVO");
        let store = DesktopSaveStore {
            root: root.clone(),
            archive_vfs_stats: HashMap::new(),
            extra_save_paths: HashSet::new(),
            _session_lock: None,
            last_vfs_fingerprints: HashMap::new(),
            persisted_save_paths: HashSet::new(),
            save_scan_frame: 0,
        };
        let original = snapshot("EV Override 1.0.1/Pilots/Rick Hardslab");

        store.persist_save_file(&original).unwrap();

        let loaded = load_saved_files_from_root(&root).unwrap();
        assert_eq!(loaded, vec![original]);
    }

    #[test]
    fn an_update_stopped_at_any_step_leaves_the_old_set_or_the_new_one() {
        let temp = tempfile::tempdir().unwrap();
        let store = DesktopSaveStore::at_root(temp.path().join("saves"), HashMap::new());
        let old = snapshot("Game/Scores");
        let new = VfsFileSnapshot {
            data_fork: b"new data fork, longer than the old one".to_vec(),
            resource_fork: b"new".to_vec(),
            finder_flags: 0x0100,
            modified_date: 789,
            ..old.clone()
        };
        let newer = VfsFileSnapshot {
            data_fork: b"newer".to_vec(),
            modified_date: 999,
            ..old.clone()
        };
        let new_metadata = save_metadata_bytes(&new).unwrap();
        let newer_metadata = save_metadata_bytes(&newer).unwrap();
        let steps = save_write_steps(&new.data_fork, &new.resource_fork, &new_metadata);
        let newer_steps = save_write_steps(&newer.data_fork, &newer.resource_fork, &newer_metadata);
        let dir = store.save_dir_for_vfs_path(&old.path);
        for done in 0..=steps.len() {
            for again in 0..=newer_steps.len() {
                if store.root().exists() {
                    fs::remove_dir_all(store.root()).unwrap();
                }
                store.persist_save_file(&old).unwrap();
                for step in &steps[..done] {
                    apply_save_write_step(&dir, step).unwrap();
                }
                // Committed by the fourth step: before it the old set, from it the new one.
                let left = if done < 4 { &old } else { &new };
                assert_eq!(
                    load_saved_files_from_root(store.root()).unwrap(),
                    vec![left.clone()],
                    "stopped after {done} steps"
                );
                // The next write (write_save_dir) settles what was left first,
                // then stops too, after `again` of its own steps.
                settle_save_dir(&dir).unwrap();
                for step in &newer_steps[..again] {
                    apply_save_write_step(&dir, step).unwrap();
                }
                let expected = if again < 4 { left } else { &newer };
                assert_eq!(
                    load_saved_files_from_root(store.root()).unwrap(),
                    vec![expected.clone()],
                    "stopped after {done} steps, then after {again}"
                );
                // A write that runs to its end replaces the set whole and leaves nothing staged.
                store.persist_save_file(&newer).unwrap();
                assert_eq!(load_saved_files_from_root(store.root()).unwrap(), vec![newer.clone()]);
                let mut names: Vec<_> = fs::read_dir(&dir)
                    .unwrap()
                    .map(|entry| entry.unwrap().file_name().into_string().unwrap())
                    .collect();
                names.sort();
                assert_eq!(names, [DATA_FORK_FILE, METADATA_FILE, RESOURCE_FORK_FILE, WRITE_LOCK_FILE]);
            }
        }
    }

    #[test]
    fn a_second_instance_replacing_the_same_save_waits_for_the_first() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("saves");
        let file = snapshot("Game/Scores");
        let store = DesktopSaveStore::at_root(root.clone(), HashMap::new());
        store.persist_save_file(&file).unwrap();
        let dir = store.save_dir_for_vfs_path(&file.path);
        // One instance is part way through replacing this save.
        let held = fs::OpenOptions::new().write(true).open(dir.join(WRITE_LOCK_FILE)).unwrap();
        held.lock().unwrap();
        let newer = VfsFileSnapshot {
            data_fork: b"newer".to_vec(),
            resource_fork: b"from the second instance".to_vec(),
            ..file.clone()
        };
        let (starting, started) = std::sync::mpsc::channel();
        let second = std::thread::spawn({
            let (root, newer) = (root.clone(), newer.clone());
            move || {
                let store = DesktopSaveStore::at_root(root, HashMap::new());
                starting.send(()).unwrap();
                store.persist_save_file(&newer)
            }
        });
        // The second writer is calling persist_save_file; without the lock it
        // would be done in milliseconds.
        started.recv().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(1000));
        assert!(
            !second.is_finished(),
            "the second instance waits for the first"
        );
        drop(held);
        second.join().unwrap().unwrap();
        assert_eq!(load_saved_files_from_root(&root).unwrap(), vec![newer]);
    }

    /// Run `act` on a second thread while this one holds the lock of `dir`,
    /// show that it waits, then release the lock and return what it did.
    fn waits_for_the_lock<T: Send + 'static>(
        dir: &Path,
        mode: LockMode,
        act: impl FnOnce() -> T + Send + 'static,
    ) -> T {
        let held = lock_save_dir(dir, mode).unwrap().unwrap();
        let (starting, started) = std::sync::mpsc::channel();
        let second = std::thread::spawn(move || {
            starting.send(()).unwrap();
            act()
        });
        started.recv().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(500));
        assert!(
            !second.is_finished(),
            "the second instance waits for the lock"
        );
        drop(held);
        second.join().unwrap()
    }

    #[test]
    fn a_second_instance_reads_a_save_only_once_its_replacement_is_done() {
        let temp = tempfile::tempdir().unwrap();
        let saves = temp.path().join("saves");
        let file = snapshot("Game/Scores");
        let store = DesktopSaveStore::at_root(saves.clone(), HashMap::new());
        store.persist_save_file(&file).unwrap();
        let dir = store.save_dir_for_vfs_path(&file.path);
        let loaded = waits_for_the_lock(&dir, LockMode::Exclusive, {
            let saves = saves.clone();
            move || {
                let mut reader = DesktopSaveStore::at_root(saves.clone(), HashMap::new());
                (
                    reader.load_saved_files(),
                    strict_snapshots(&saves, LockMode::Shared).unwrap(),
                )
            }
        });
        assert_eq!(loaded, (vec![file.clone()], vec![file]));
    }

    #[test]
    fn a_second_instance_deletes_a_save_only_once_its_readers_are_done_and_keeps_the_lock() {
        let temp = tempfile::tempdir().unwrap();
        let saves = temp.path().join("saves");
        let file = snapshot("Game/Scores");
        let store = DesktopSaveStore::at_root(saves.clone(), HashMap::new());
        store.persist_save_file(&file).unwrap();
        let dir = store.save_dir_for_vfs_path(&file.path);
        waits_for_the_lock(&dir, LockMode::Shared, {
            let (saves, path) = (saves.clone(), file.path.clone());
            move || DesktopSaveStore::at_root(saves, HashMap::new()).delete_save_file(&path)
        })
        .unwrap();
        assert!(load_saved_files_from_root(&saves).unwrap().is_empty());
        let names: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        assert_eq!(names, [WRITE_LOCK_FILE], "the lock file outlives its save");
        // The same save written again reuses the directory and its lock.
        store.persist_save_file(&file).unwrap();
        assert_eq!(load_saved_files_from_root(&saves).unwrap(), vec![file]);
    }

    #[test]
    fn a_save_written_before_locks_gets_its_lock_from_the_first_read_so_a_writer_waits() {
        let temp = tempfile::tempdir().unwrap();
        let saves = temp.path().join("saves");
        let file = snapshot("Game/Scores");
        let store = DesktopSaveStore::at_root(saves.clone(), HashMap::new());
        store.persist_save_file(&file).unwrap();
        let dir = store.save_dir_for_vfs_path(&file.path);
        // As a save from before locks: no lock file.
        fs::remove_file(dir.join(WRITE_LOCK_FILE)).unwrap();
        assert_eq!(load_saved_files_from_root(&saves).unwrap(), vec![file.clone()]);
        assert!(dir.join(WRITE_LOCK_FILE).is_file(), "the read made the lock a later writer waits on");
        waits_for_the_lock(&dir, LockMode::Shared, {
            let (saves, file) = (saves.clone(), file.clone());
            move || DesktopSaveStore::at_root(saves, HashMap::new()).persist_save_file(&file)
        })
        .unwrap();
    }

    #[test]
    fn two_instances_on_one_root_never_read_a_mixed_or_half_deleted_save() {
        let temp = tempfile::tempdir().unwrap();
        let saves = temp.path().join("saves");
        let first = snapshot("Game/Scores");
        let second = VfsFileSnapshot {
            data_fork: vec![7; 4096],
            resource_fork: b"second".to_vec(),
            modified_date: 999,
            ..first.clone()
        };
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        // One instance keeps replacing and deleting the save; the other keeps
        // loading it, as two copies of one game on the default save folder do.
        let writer = std::thread::spawn({
            let (saves, first, second, stop) =
                (saves.clone(), first.clone(), second.clone(), stop.clone());
            move || {
                let store = DesktopSaveStore::at_root(saves, HashMap::new());
                let mut round = 0usize;
                while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                    match round % 3 {
                        0 => store.persist_save_file(&first).unwrap(),
                        1 => store.persist_save_file(&second).unwrap(),
                        _ => store.delete_save_file(&first.path).unwrap(),
                    }
                    round += 1;
                }
                round
            }
        });
        let started = std::time::Instant::now();
        let mut reads = 0;
        while started.elapsed() < std::time::Duration::from_millis(1500) {
            let loaded = load_saved_files_from_root(&saves).unwrap();
            assert!(
                loaded.is_empty() || loaded == [first.clone()] || loaded == [second.clone()],
                "read {reads} found a mixed save: {loaded:?}"
            );
            reads += 1;
        }
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        let rounds = writer.join().unwrap();
        assert!(
            rounds > 3 && reads > 3,
            "both instances ran ({rounds} writes, {reads} reads)"
        );
    }

    #[test]
    fn play_export_preserves_changed_forks_metadata_new_files_and_deletions() {
        let temp = tempfile::tempdir().unwrap();
        let mut runner = FixtureRunner::new(8 * 1024 * 1024, FixtureRunnerConfig::default());
        let unchanged = snapshot("Pilots/Unchanged");
        let mut changed = snapshot("System Folder/Preferences/Test Prefs");
        let mut metadata_only = snapshot("Pilots/Metadata");
        let removed = snapshot("Pilots/Removed");
        for file in [&unchanged, &changed, &metadata_only, &removed] {
            runner.import_vfs_file(file);
        }
        let export = PlaySaveExport::new(&mut runner);
        // Same sizes and dates must not hide writes to either fork.
        changed.data_fork[0] = 9;
        changed.resource_fork[0] = 8;
        metadata_only.created_date += 1;
        runner.import_vfs_file(&changed);
        runner.import_vfs_file(&metadata_only);
        let added = snapshot("Pilots/New");
        runner.import_vfs_file(&added);
        assert!(runner.remove_vfs_file(&removed.path));
        let report = export.write(temp.path(), &mut runner).unwrap();
        assert_eq!(report.changed_files, 3);
        assert_eq!(report.deleted_files, 1);
        let root = temp.path().join(report.directory);
        let mut loaded = load_saved_files_from_root(&root.join("files")).unwrap();
        loaded.sort_by(|a, b| a.path.cmp(&b.path));
        let mut expected = vec![added, changed, metadata_only];
        expected.sort_by(|a, b| a.path.cmp(&b.path));
        assert_eq!(loaded, expected);
        assert_eq!(runner.vfs_file_snapshot(&unchanged.path), Some(unchanged));
        let manifest: serde_json::Value =
            serde_json::from_slice(&fs::read(root.join("manifest.json")).unwrap()).unwrap();
        assert_eq!(manifest["schema"], "systemless-play-save-export-v1");
        assert_eq!(manifest["deleted_files"], serde_json::json!([removed.path]));
        for file in &loaded {
            let entry = manifest["files"]
                .as_array()
                .unwrap()
                .iter()
                .find(|entry| entry["path"] == file.path)
                .unwrap();
            assert_eq!(
                entry["data_sha256"],
                format!("{:x}", Sha256::digest(&file.data_fork))
            );
            assert_eq!(
                entry["resource_sha256"],
                format!("{:x}", Sha256::digest(&file.resource_fork))
            );
        }
    }

    #[test]
    fn play_export_refuses_to_replace_a_previous_export() {
        let temp = tempfile::tempdir().unwrap();
        let mut runner = FixtureRunner::new(8 * 1024 * 1024, FixtureRunnerConfig::default());
        let export = PlaySaveExport::new(&mut runner);
        let report = export.write(temp.path(), &mut runner).unwrap();
        let root = temp.path().join(report.directory);
        let manifest = fs::read(root.join("manifest.json")).unwrap();
        fs::write(root.join("sentinel"), b"retained").unwrap();
        assert_eq!(
            export.write(temp.path(), &mut runner).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(fs::read(root.join("sentinel")).unwrap(), b"retained");
        assert_eq!(fs::read(root.join("manifest.json")).unwrap(), manifest);
    }

    #[test]
    fn sync_skips_unchanged_archive_files_but_persists_modified_saves() {
        let temp = tempfile::tempdir().unwrap();
        let game_path = temp.path().join("EVO.sit");
        let mut runner = FixtureRunner::new(8 * 1024 * 1024, FixtureRunnerConfig::default());
        let mut packaged = snapshot("EV Override 1.0.1/Pilots/Packaged Pilot");
        runner.import_vfs_file(&packaged);

        fs::write(&game_path, b"archive").unwrap();
        let data = temp.path().join("data");
        let root = prepare_store(&game_path, &data, None).unwrap();
        let mut store = DesktopSaveStore::at_root(root, vfs_stats(&mut runner));
        store.sync_save_files_now(&mut runner);
        assert!(load_saved_files_from_root(store.root()).unwrap().is_empty());

        packaged.resource_fork.push(8);
        packaged.modified_date += 1;
        runner.import_vfs_file(&packaged);
        store.sync_save_files_now(&mut runner);

        let loaded = load_saved_files_from_root(store.root()).unwrap();
        assert_eq!(loaded, vec![packaged]);
    }

    #[test]
    fn reset_preferences_removes_only_system_folder_preferences() {
        let base =
            std::env::temp_dir().join(format!("systemless-reset-prefs-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let game_path = base.join("Deimos Rising.sit");
        let root = legacy_root_for_game_path(&game_path);
        let store = DesktopSaveStore {
            root: root.clone(),
            archive_vfs_stats: HashMap::new(),
            extra_save_paths: HashSet::new(),
            _session_lock: None,
            last_vfs_fingerprints: HashMap::new(),
            persisted_save_paths: HashSet::new(),
            save_scan_frame: 0,
        };
        store
            .persist_save_file(&snapshot("System Folder/Preferences/Deimos Prefs"))
            .unwrap();
        store
            .persist_save_file(&snapshot("Pilots/Rick Hardslab"))
            .unwrap();

        assert_eq!(reset_preferences_in_root(&root).unwrap(), 1);
        let prefs = store.save_dir_for_vfs_path("System Folder/Preferences/Deimos Prefs");
        assert!(prefs.join(WRITE_LOCK_FILE).is_file(), "the reset keeps the save's lock file");
        let loaded = load_saved_files_from_root(&root).unwrap();
        assert_eq!(loaded, vec![snapshot("Pilots/Rick Hardslab")]);
        assert_eq!(reset_preferences_in_root(&root).unwrap(), 0);

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn user_save_filter_skips_system_support_files() {
        assert!(is_user_save_path("Pilots/Rick Hardslab"));
        assert!(is_user_save_path("Games/My Saved Game"));

        assert!(!is_user_save_path(""));
        assert!(is_user_save_path(
            "System Folder/Preferences/EV Override License"
        ));
        assert!(!is_user_save_path("Temporary Items/scratch"));
        assert!(!is_user_save_path("Trash/Old Pilot"));
        assert!(!is_user_save_path("Desktop DB"));
        assert!(!is_user_save_path("Desktop DF"));
        assert!(!is_user_save_path("TheVolume"));
        assert!(!is_user_save_path("__rsrc__/Pilots/Rick Hardslab"));
    }
    fn write_snapshot(root: &Path, file: &VfsFileSnapshot) {
        DesktopSaveStore::at_root(root.to_path_buf(), HashMap::new())
            .persist_save_file(file)
            .unwrap();
    }

    #[test]
    fn content_identity_survives_moves_renames_and_copies_but_not_updates() {
        let temp = tempfile::tempdir().unwrap();
        let data = temp.path().join("data");
        let original = temp.path().join("Original.sit");
        fs::write(&original, b"abc").unwrap();
        let root = prepare_store(&original, &data, None).unwrap();
        assert_eq!(
            root.file_name().unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        write_snapshot(&root, &snapshot("Game/Pilot"));
        let renamed = temp.path().join("Renamed.sit");
        fs::rename(&original, &renamed).unwrap();
        assert_eq!(prepare_store(&renamed, &data, None).unwrap(), root);
        let folder = temp.path().join("Moved");
        fs::create_dir(&folder).unwrap();
        let moved = folder.join("Renamed.sit");
        fs::rename(&renamed, &moved).unwrap();
        assert_eq!(prepare_store(&moved, &data, None).unwrap(), root);
        let copy = temp.path().join("Copy.sit");
        fs::copy(&moved, &copy).unwrap();
        assert_eq!(prepare_store(&copy, &data, None).unwrap(), root);
        assert_eq!(
            load_saved_files_from_root(&root).unwrap(),
            vec![snapshot("Game/Pilot")]
        );
        let manifest = read_manifest(&root).unwrap();
        assert_eq!(manifest.display_name, "Copy.sit");
        assert_eq!(manifest.source_paths.len(), 4);
        fs::write(&copy, b"updated").unwrap();
        let updated = prepare_store(&copy, &data, None).unwrap();
        assert_ne!(updated, root);
        assert!(load_saved_files_from_root(&updated).unwrap().is_empty());
        prepare_store(&copy, &data, Some(&root)).unwrap();
        assert_eq!(
            load_saved_files_from_root(&updated).unwrap(),
            vec![snapshot("Game/Pilot")]
        );
        let manifest = read_manifest(&updated).unwrap();
        assert_eq!(
            manifest.imports[0].sha256.as_deref(),
            Some(read_manifest(&root).unwrap().sha256.as_str())
        );
    }

    #[test]
    fn legacy_migration_preserves_both_forks_metadata_and_the_original() {
        let temp = tempfile::tempdir().unwrap();
        let game = temp.path().join("Game.sit");
        fs::write(&game, b"archive").unwrap();
        let legacy = legacy_root_for_game_path(&game);
        let original = snapshot("Game/Pilots/Rick");
        write_snapshot(&legacy, &original);
        let root = prepare_store(&game, &temp.path().join("data"), None).unwrap();
        assert_eq!(
            load_saved_files_from_root(&root).unwrap(),
            vec![original.clone()]
        );
        assert_eq!(load_saved_files_from_root(&legacy).unwrap(), vec![original]);
        assert_eq!(
            read_manifest(&root).unwrap().imports[0].source,
            fs::canonicalize(legacy).unwrap().to_string_lossy()
        );
    }

    #[test]
    fn new_store_wins_and_explicit_recovery_rejects_all_conflicts_before_writing() {
        let temp = tempfile::tempdir().unwrap();
        let game = temp.path().join("Game.sit");
        fs::write(&game, b"archive").unwrap();
        let data = temp.path().join("data");
        let root = prepare_store(&game, &data, None).unwrap();
        write_snapshot(&root, &snapshot("Game/Pilot"));
        let legacy = legacy_root_for_game_path(&game);
        let mut other = snapshot("game/pilot");
        other.data_fork = b"legacy".to_vec();
        write_snapshot(&legacy, &other);
        write_snapshot(&legacy, &snapshot("Game/Other Pilot"));
        assert_eq!(prepare_store(&game, &data, None).unwrap(), root);
        assert_eq!(
            load_saved_files_from_root(&root).unwrap(),
            vec![snapshot("Game/Pilot")]
        );
        let before = fs::read(root.join("manifest.json")).unwrap();
        assert_eq!(
            prepare_store(&game, &data, Some(&legacy))
                .unwrap_err()
                .kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(fs::read(root.join("manifest.json")).unwrap(), before);
        assert_eq!(
            load_saved_files_from_root(&root).unwrap(),
            vec![snapshot("Game/Pilot")]
        );
        assert_eq!(load_saved_files_from_root(&legacy).unwrap().len(), 2);
        let recovery = temp.path().join("old-location");
        write_snapshot(&recovery, &snapshot("Game/Recovered"));
        prepare_store(&game, &data, Some(&recovery)).unwrap();
        assert_eq!(load_saved_files_from_root(&root).unwrap().len(), 2);
        assert_eq!(
            load_saved_files_from_root(&recovery).unwrap(),
            vec![snapshot("Game/Recovered")]
        );
    }

    #[test]
    fn an_import_leaves_its_source_as_it_was_and_lands_over_a_deleted_save() {
        let temp = tempfile::tempdir().unwrap();
        let game = temp.path().join("Game.sit");
        fs::write(&game, b"archive").unwrap();
        let data = temp.path().join("data");
        let saves = prepare_store(&game, &data, None).unwrap();
        let live = DesktopSaveStore::at_root(saves.clone(), HashMap::new());
        live.persist_save_file(&snapshot("Game/Pilot")).unwrap();
        live.delete_save_file("Game/Pilot").unwrap();
        // A store written before saves were locked: no lock files at all.
        let source = temp.path().join("old-location");
        write_snapshot(&source, &snapshot("Game/Pilot"));
        let source_dir = DesktopSaveStore::at_root(source.clone(), HashMap::new())
            .save_dir_for_vfs_path("Game/Pilot");
        fs::remove_file(source_dir.join(WRITE_LOCK_FILE)).unwrap();
        prepare_store(&game, &data, Some(&source)).unwrap();
        assert_eq!(
            load_saved_files_from_root(&saves).unwrap(),
            vec![snapshot("Game/Pilot")]
        );
        assert!(!source_dir.join(WRITE_LOCK_FILE).exists());
        // Read as an import reads it: the source still holds its save, and no lock file.
        assert_eq!(
            strict_snapshots(&source, LockMode::SharedIfPresent).unwrap(),
            vec![snapshot("Game/Pilot")]
        );
        assert!(!source_dir.join(WRITE_LOCK_FILE).exists());
    }

    #[test]
    fn failed_migration_does_not_publish_a_partial_store() {
        let temp = tempfile::tempdir().unwrap();
        let game = temp.path().join("Game.sit");
        fs::write(&game, b"archive").unwrap();
        let legacy = legacy_root_for_game_path(&game);
        write_snapshot(&legacy, &snapshot("Game/Pilot"));
        fs::create_dir_all(legacy.join("Broken")).unwrap();
        fs::write(legacy.join("Broken/metadata.json"), b"not json").unwrap();
        let data = temp.path().join("data");
        assert!(prepare_store(&game, &data, None).is_err());
        assert!(!data
            .join("saves")
            .join(archive_digest(&game).unwrap())
            .exists());
        fs::remove_dir_all(legacy.join("Broken")).unwrap();
        let root = prepare_store(&game, &data, None).unwrap();
        assert_eq!(load_saved_files_from_root(&root).unwrap().len(), 1);
    }

    #[test]
    fn unknown_manifest_version_is_not_overwritten() {
        let temp = tempfile::tempdir().unwrap();
        let game = temp.path().join("Game.sit");
        fs::write(&game, b"archive").unwrap();
        let data = temp.path().join("data");
        let root = prepare_store(&game, &data, None).unwrap();
        let mut manifest = read_manifest(&root).unwrap();
        manifest.version = 2;
        let bytes = manifest_bytes(&manifest).unwrap();
        fs::write(root.join("manifest.json"), &bytes).unwrap();
        assert!(prepare_store(&game, &data, None).is_err());
        assert_eq!(fs::read(root.join("manifest.json")).unwrap(), bytes);
    }

    #[cfg(unix)]
    #[test]
    fn read_only_source_directory_does_not_prevent_saving() {
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("source");
        fs::create_dir(&source).unwrap();
        let game = source.join("Game.sit");
        fs::write(&game, b"archive").unwrap();
        fs::set_permissions(&source, fs::Permissions::from_mode(0o555)).unwrap();
        let result = prepare_store(&game, &temp.path().join("data"), None);
        fs::set_permissions(&source, fs::Permissions::from_mode(0o755)).unwrap();
        let root = result.unwrap();
        write_snapshot(&root, &snapshot("Game/Pilot"));
        assert_eq!(load_saved_files_from_root(&root).unwrap().len(), 1);
        assert!(!source.join(".systemless").exists());
    }
    #[test]
    fn guest_filenames_cannot_collide_with_store_metadata_or_viewport_cache() {
        let temp = tempfile::tempdir().unwrap();
        let game = temp.path().join("Game.sit");
        fs::write(&game, b"archive").unwrap();
        let root = prepare_store(&game, &temp.path().join("data"), None).unwrap();
        fs::write(root.join("viewport.json"), b"viewport").unwrap();
        for name in ["manifest.json", "manifest.json. ", "viewport.json"] {
            write_snapshot(&root, &snapshot(name));
        }
        assert_eq!(
            load_saved_files_from_root(&root).unwrap(),
            vec![
                snapshot("manifest.json"),
                snapshot("manifest.json. "),
                snapshot("viewport.json")
            ]
        );
        assert_eq!(read_manifest(&root).unwrap().version, 1);
        assert_eq!(fs::read(root.join("viewport.json")).unwrap(), b"viewport");
    }

    #[test]
    fn legacy_guest_manifest_filename_is_migrated_as_a_snapshot() {
        let temp = tempfile::tempdir().unwrap();
        let game = temp.path().join("Game.sit");
        fs::write(&game, b"archive").unwrap();
        let legacy = legacy_root_for_game_path(&game);
        write_snapshot(&legacy, &snapshot("manifest.json"));
        // Recreate the legacy format, which did not reserve this component.
        fs::rename(
            legacy.join(percent_encode_all(b"manifest.json")),
            legacy.join("manifest.json"),
        )
        .unwrap();
        let root = prepare_store(&game, &temp.path().join("data"), None).unwrap();
        assert_eq!(
            load_saved_files_from_root(&root).unwrap(),
            vec![snapshot("manifest.json")]
        );
        assert_eq!(
            load_saved_files_from_root(&legacy).unwrap(),
            vec![snapshot("manifest.json")]
        );
        assert_eq!(read_manifest(&root).unwrap().imports[0].sha256, None);
    }
    #[test]
    fn changed_archive_does_not_automatically_reimport_a_retained_legacy_backup() {
        let temp = tempfile::tempdir().unwrap();
        let game = temp.path().join("Game.sit");
        fs::write(&game, b"original archive").unwrap();
        let data = temp.path().join("data");
        let legacy = legacy_root_for_game_path(&game);
        write_snapshot(&legacy, &snapshot("Game/Pilot"));
        let original = prepare_store(&game, &data, None).unwrap();
        assert_eq!(load_saved_files_from_root(&original).unwrap().len(), 1);
        fs::write(&game, b"updated archive").unwrap();
        let updated = prepare_store(&game, &data, None).unwrap();
        assert_ne!(updated, original);
        assert!(load_saved_files_from_root(&updated).unwrap().is_empty());
        assert!(read_manifest(&updated).unwrap().imports.is_empty());
        assert_eq!(load_saved_files_from_root(&legacy).unwrap().len(), 1);
        prepare_store(&game, &data, Some(&legacy)).unwrap();
        assert_eq!(
            load_saved_files_from_root(&updated).unwrap(),
            vec![snapshot("Game/Pilot")]
        );
    }
}
