//! `std::fs`, but for one folder whose files are read from a packed file held in memory
//! (feature `packed-data`): the archive `tools/web/pack.py` writes, repeated records of a
//! little-endian u32 path length, the UTF-8 path, a u32 data length and the data.
//! The packed folder is read-only; every other path goes to the system.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs as sys;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::OnceLock;
use std::time::SystemTime;

pub use std::fs::{
    FileTimes, Permissions, TryLockError, create_dir, create_dir_all, remove_dir, remove_dir_all,
    remove_file, rename, set_permissions, write,
};

#[derive(Clone, Copy)]
enum Node {
    File(&'static [u8]),
    Dir,
}

struct Pack {
    /// The folder's path, as `key` writes it, with a `/` after it.
    root: String,
    nodes: BTreeMap<String, Node>,
    /// The packed file's own, for what is asked of a packed one beyond its kind and length.
    file: sys::Metadata,
}

static PACK: OnceLock<Pack> = OnceLock::new();

/// An absolute path with `/` between its parts; `None` for a relative one, which is the
/// system's (the packed folder is mounted, and asked for, by its whole path).
fn key(path: &Path) -> Option<String> {
    if !path.has_root() {
        return None;
    }
    let mut out = String::with_capacity(path.as_os_str().len());
    for c in path.components() {
        match c {
            Component::Prefix(p) => out.push_str(&p.as_os_str().to_string_lossy()),
            Component::Normal(p) => {
                out.push('/');
                out.push_str(&p.to_string_lossy());
            }
            Component::ParentDir => out.truncate(out.rfind('/').unwrap_or(0)),
            Component::RootDir | Component::CurDir => {}
        }
    }
    Some(out)
}

/// The packed node at `path`: `None` when the path is the system's.
fn find(path: &Path) -> Option<io::Result<Node>> {
    let pack = PACK.get()?;
    let mut k = key(path)?;
    k.push('/');
    let rest = k.strip_prefix(&pack.root)?;
    let node = pack.nodes.get(rest.trim_end_matches('/')).copied();
    Some(node.ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            format!("{}: not found", path.display()),
        )
    }))
}

/// Reads `<root>.bin` and answers for `root` from it, when that file is there and the folder
/// isn't. The number of files, or `None` when there is nothing to mount.
pub fn mount_packed(root: &Path) -> io::Result<Option<usize>> {
    let mut name = root.as_os_str().to_owned();
    name.push(".bin");
    let file = PathBuf::from(name);
    if sys::metadata(root).is_ok() || sys::metadata(&file).is_err() {
        return Ok(None);
    }
    let root = std::path::absolute(root)?;
    let own = sys::metadata(&file)?;
    let bytes: &'static [u8] = Vec::leak(sys::read(&file)?);
    let bad = || io::Error::new(io::ErrorKind::InvalidData, "truncated packed data");
    let mut at = 0usize;
    let mut record = || -> io::Result<&'static [u8]> {
        let n = bytes.get(at..at + 4).ok_or_else(bad)?;
        let n = u32::from_le_bytes([n[0], n[1], n[2], n[3]]) as usize;
        let data = bytes.get(at + 4..at + 4 + n).ok_or_else(bad)?;
        at += 4 + n;
        Ok(data)
    };
    let mut nodes = BTreeMap::from([(String::new(), Node::Dir)]);
    let mut files = 0;
    let mut left = bytes.len();
    while left > 0 {
        let (path, data) = (record()?, record()?);
        left -= 8 + path.len() + data.len();
        let path = std::str::from_utf8(path).map_err(|_| bad())?;
        let mut parent = path;
        while let Some(i) = parent.rfind('/') {
            parent = &parent[..i];
            if nodes.insert(parent.to_owned(), Node::Dir).is_some() {
                break;
            }
        }
        nodes.insert(path.to_owned(), Node::File(data));
        files += 1;
    }
    let root = key(&root).ok_or_else(bad)? + "/";
    let pack = Pack {
        root,
        nodes,
        file: own,
    };
    let _ = PACK.set(pack);
    Ok(Some(files))
}

fn is_folder() -> io::Error {
    io::Error::new(io::ErrorKind::IsADirectory, "is a folder")
}

fn bytes(node: io::Result<Node>) -> io::Result<&'static [u8]> {
    match node? {
        Node::File(d) => Ok(d),
        Node::Dir => Err(is_folder()),
    }
}

pub fn exists<P: AsRef<Path>>(path: P) -> io::Result<bool> {
    match find(path.as_ref()) {
        Some(node) => Ok(node.is_ok()),
        None => sys::exists(path),
    }
}

pub fn read<P: AsRef<Path>>(path: P) -> io::Result<Vec<u8>> {
    match find(path.as_ref()) {
        Some(node) => Ok(bytes(node)?.to_vec()),
        None => sys::read(path),
    }
}

pub fn read_to_string<P: AsRef<Path>>(path: P) -> io::Result<String> {
    match find(path.as_ref()) {
        Some(node) => String::from_utf8(bytes(node)?.to_vec())
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string())),
        None => sys::read_to_string(path),
    }
}

pub fn copy<P: AsRef<Path>, Q: AsRef<Path>>(from: P, to: Q) -> io::Result<u64> {
    match find(from.as_ref()) {
        Some(node) => {
            let data = bytes(node)?;
            sys::write(to, data)?;
            Ok(data.len() as u64)
        }
        None => sys::copy(from, to),
    }
}

pub fn hard_link<P: AsRef<Path>, Q: AsRef<Path>>(from: P, to: Q) -> io::Result<()> {
    match find(from.as_ref()) {
        Some(_) => Err(io::ErrorKind::Unsupported.into()),
        None => sys::hard_link(from, to),
    }
}

pub fn canonicalize<P: AsRef<Path>>(path: P) -> io::Result<PathBuf> {
    match find(path.as_ref()) {
        Some(node) => node.map(|_| path.as_ref().to_path_buf()),
        None => sys::canonicalize(path),
    }
}

pub fn read_link<P: AsRef<Path>>(path: P) -> io::Result<PathBuf> {
    match find(path.as_ref()) {
        Some(_) => Err(io::ErrorKind::InvalidInput.into()),
        None => sys::read_link(path),
    }
}

#[derive(Clone, Copy, Debug)]
pub struct FileType {
    dir: bool,
    file: bool,
    link: bool,
}
impl FileType {
    pub fn is_file(&self) -> bool {
        self.file
    }
    pub fn is_dir(&self) -> bool {
        self.dir
    }
    pub fn is_symlink(&self) -> bool {
        self.link
    }
}
impl From<sys::FileType> for FileType {
    fn from(t: sys::FileType) -> Self {
        Self {
            dir: t.is_dir(),
            file: t.is_file(),
            link: t.is_symlink(),
        }
    }
}

#[derive(Clone, Debug)]
pub enum Metadata {
    System(sys::Metadata),
    Packed { dir: bool, len: u64 },
}
impl Metadata {
    /// The system's: a packed file's is that of the file it is packed in.
    fn system(&self) -> &sys::Metadata {
        match self {
            Self::System(m) => m,
            Self::Packed { .. } => &PACK.get().expect("a packed file is of a mounted pack").file,
        }
    }
    pub fn permissions(&self) -> Permissions {
        self.system().permissions()
    }
    fn of(node: Node) -> Self {
        match node {
            Node::File(d) => Self::Packed {
                dir: false,
                len: d.len() as u64,
            },
            Node::Dir => Self::Packed { dir: true, len: 0 },
        }
    }
    pub fn file_type(&self) -> FileType {
        match self {
            Self::System(m) => m.file_type().into(),
            Self::Packed { dir, .. } => FileType {
                dir: *dir,
                file: !dir,
                link: false,
            },
        }
    }
    pub fn is_file(&self) -> bool {
        self.file_type().is_file()
    }
    pub fn is_dir(&self) -> bool {
        self.file_type().is_dir()
    }
    pub fn is_symlink(&self) -> bool {
        self.file_type().is_symlink()
    }
    #[allow(clippy::len_without_is_empty)]
    pub fn len(&self) -> u64 {
        match self {
            Self::System(m) => m.len(),
            Self::Packed { len, .. } => *len,
        }
    }
    pub fn modified(&self) -> io::Result<SystemTime> {
        match self {
            Self::System(m) => m.modified(),
            Self::Packed { .. } => self.system().modified(),
        }
    }
    pub fn created(&self) -> io::Result<SystemTime> {
        match self {
            Self::System(m) => m.created(),
            Self::Packed { .. } => self.modified(),
        }
    }
    pub fn accessed(&self) -> io::Result<SystemTime> {
        match self {
            Self::System(m) => m.accessed(),
            Self::Packed { .. } => self.modified(),
        }
    }
}

#[cfg(unix)]
macro_rules! system_metadata {
    ($($name:ident: $of:ty),*) => {
        impl std::os::unix::fs::MetadataExt for Metadata {
            $(fn $name(&self) -> $of {
                std::os::unix::fs::MetadataExt::$name(self.system())
            })*
            fn size(&self) -> u64 {
                self.len()
            }
        }
    };
}
#[cfg(unix)]
system_metadata!(dev: u64, ino: u64, mode: u32, nlink: u64, uid: u32, gid: u32, rdev: u64,
    atime: i64, atime_nsec: i64, mtime: i64, mtime_nsec: i64, ctime: i64, ctime_nsec: i64,
    blksize: u64, blocks: u64);

pub fn metadata<P: AsRef<Path>>(path: P) -> io::Result<Metadata> {
    match find(path.as_ref()) {
        Some(node) => node.map(Metadata::of),
        None => sys::metadata(path).map(Metadata::System),
    }
}

pub fn symlink_metadata<P: AsRef<Path>>(path: P) -> io::Result<Metadata> {
    match find(path.as_ref()) {
        Some(node) => node.map(Metadata::of),
        None => sys::symlink_metadata(path).map(Metadata::System),
    }
}

#[derive(Debug)]
pub enum DirEntry {
    System(sys::DirEntry),
    Packed(PathBuf, Metadata),
}
impl DirEntry {
    pub fn path(&self) -> PathBuf {
        match self {
            Self::System(e) => e.path(),
            Self::Packed(p, _) => p.clone(),
        }
    }
    pub fn file_name(&self) -> OsString {
        match self {
            Self::System(e) => e.file_name(),
            Self::Packed(p, _) => p.file_name().unwrap_or_default().to_owned(),
        }
    }
    pub fn file_type(&self) -> io::Result<FileType> {
        match self {
            Self::System(e) => e.file_type().map(Into::into),
            Self::Packed(_, m) => Ok(m.file_type()),
        }
    }
    pub fn metadata(&self) -> io::Result<Metadata> {
        match self {
            Self::System(e) => e.metadata().map(Metadata::System),
            Self::Packed(_, m) => Ok(m.clone()),
        }
    }
}

pub enum ReadDir {
    System(sys::ReadDir),
    Packed(std::vec::IntoIter<DirEntry>),
}
impl Iterator for ReadDir {
    type Item = io::Result<DirEntry>;
    fn next(&mut self) -> Option<Self::Item> {
        match self {
            Self::System(d) => d.next().map(|e| e.map(DirEntry::System)),
            Self::Packed(d) => d.next().map(Ok),
        }
    }
}

pub fn read_dir<P: AsRef<Path>>(path: P) -> io::Result<ReadDir> {
    let path = path.as_ref();
    let (Some(node), Some(pack)) = (find(path), PACK.get()) else {
        return sys::read_dir(path).map(ReadDir::System);
    };
    if matches!(node?, Node::File(_)) {
        return Err(io::Error::new(io::ErrorKind::NotADirectory, "a file"));
    }
    let whole = key(path).unwrap_or_default() + "/";
    let prefix = &whole[pack.root.len()..];
    // Each entry, and past everything below one that is a folder.
    let mut entries = Vec::new();
    let mut from = prefix.to_owned();
    while let Some((name, node)) = pack.nodes.range(from.clone()..).next() {
        let Some(own) = name.strip_prefix(prefix) else {
            break;
        };
        from.clone_from(name);
        if own.is_empty() {
            from.push('\0');
            continue;
        }
        if own.contains('/') {
            // Below a folder already listed: `0` is what follows `/`.
            from.truncate(prefix.len() + own.find('/').unwrap_or(0));
            from.push('0');
            continue;
        }
        entries.push(DirEntry::Packed(path.join(own), Metadata::of(*node)));
        from.push('\0');
    }
    Ok(ReadDir::Packed(entries.into_iter()))
}

/// An open file: the system's, or a packed one's bytes.
#[derive(Debug)]
pub enum File {
    System(sys::File),
    Packed(io::Cursor<&'static [u8]>),
}
fn read_only() -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, "packed data is read-only")
}
// `File::lock` and its kin are newer than the workspace's MSRV; the game's own code calls them already.
#[allow(clippy::incompatible_msrv)]
impl File {
    pub fn open<P: AsRef<Path>>(path: P) -> io::Result<Self> {
        match find(path.as_ref()) {
            Some(node) => Ok(Self::Packed(io::Cursor::new(bytes(node)?))),
            None => sys::File::open(path).map(Self::System),
        }
    }
    pub fn create<P: AsRef<Path>>(path: P) -> io::Result<Self> {
        sys::File::create(path).map(Self::System)
    }
    pub fn create_new<P: AsRef<Path>>(path: P) -> io::Result<Self> {
        sys::File::create_new(path).map(Self::System)
    }
    pub fn options() -> OpenOptions {
        OpenOptions::new()
    }
    fn system(&self) -> io::Result<&sys::File> {
        match self {
            Self::System(f) => Ok(f),
            Self::Packed(_) => Err(read_only()),
        }
    }
    pub fn metadata(&self) -> io::Result<Metadata> {
        match self {
            Self::System(f) => f.metadata().map(Metadata::System),
            Self::Packed(c) => Ok(Metadata::of(Node::File(c.get_ref()))),
        }
    }
    pub fn set_len(&self, size: u64) -> io::Result<()> {
        self.system()?.set_len(size)
    }
    pub fn set_modified(&self, time: SystemTime) -> io::Result<()> {
        self.system()?.set_modified(time)
    }
    pub fn set_times(&self, times: FileTimes) -> io::Result<()> {
        self.system()?.set_times(times)
    }
    pub fn sync_all(&self) -> io::Result<()> {
        self.system()?.sync_all()
    }
    pub fn sync_data(&self) -> io::Result<()> {
        self.system()?.sync_data()
    }
    pub fn try_clone(&self) -> io::Result<Self> {
        match self {
            Self::System(f) => f.try_clone().map(Self::System),
            Self::Packed(c) => Ok(Self::Packed(c.clone())),
        }
    }
    pub fn lock(&self) -> io::Result<()> {
        self.system()?.lock()
    }
    pub fn try_lock(&self) -> Result<(), TryLockError> {
        self.system().map_err(TryLockError::Error)?.try_lock()
    }
    pub fn unlock(&self) -> io::Result<()> {
        self.system()?.unlock()
    }
}
impl From<File> for std::process::Stdio {
    fn from(f: File) -> Self {
        match f {
            File::System(f) => f.into(),
            File::Packed(_) => Self::null(),
        }
    }
}
impl Read for File {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::System(f) => f.read(buf),
            Self::Packed(c) => c.read(buf),
        }
    }
}
impl Read for &File {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let mut f = self.system()?;
        f.read(buf)
    }
}
impl Write for File {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let mut f = self.system()?;
        f.write(buf)
    }
    fn flush(&mut self) -> io::Result<()> {
        let mut f = self.system()?;
        f.flush()
    }
}
impl Write for &File {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let mut f = self.system()?;
        f.write(buf)
    }
    fn flush(&mut self) -> io::Result<()> {
        let mut f = self.system()?;
        f.flush()
    }
}
impl Seek for File {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        match self {
            Self::System(f) => f.seek(to),
            Self::Packed(c) => c.seek(to),
        }
    }
}

/// `std::fs::OpenOptions`, opening a [`File`].
#[derive(Clone, Debug)]
pub struct OpenOptions {
    system: sys::OpenOptions,
    writes: bool,
}
impl Default for OpenOptions {
    fn default() -> Self {
        Self::new()
    }
}
impl OpenOptions {
    pub fn new() -> Self {
        Self {
            system: sys::OpenOptions::new(),
            writes: false,
        }
    }
    pub fn read(&mut self, on: bool) -> &mut Self {
        self.system.read(on);
        self
    }
    pub fn write(&mut self, on: bool) -> &mut Self {
        self.writes |= on;
        self.system.write(on);
        self
    }
    pub fn append(&mut self, on: bool) -> &mut Self {
        self.writes |= on;
        self.system.append(on);
        self
    }
    pub fn truncate(&mut self, on: bool) -> &mut Self {
        self.system.truncate(on);
        self
    }
    pub fn create(&mut self, on: bool) -> &mut Self {
        self.system.create(on);
        self
    }
    pub fn create_new(&mut self, on: bool) -> &mut Self {
        self.system.create_new(on);
        self
    }
    pub fn open<P: AsRef<Path>>(&self, path: P) -> io::Result<File> {
        match find(path.as_ref()) {
            Some(_) if self.writes => Err(read_only()),
            Some(_) => File::open(path),
            None => self.system.open(path).map(File::System),
        }
    }
}

#[cfg(unix)]
impl std::os::unix::fs::OpenOptionsExt for OpenOptions {
    fn mode(&mut self, mode: u32) -> &mut Self {
        std::os::unix::fs::OpenOptionsExt::mode(&mut self.system, mode);
        self
    }
    fn custom_flags(&mut self, flags: i32) -> &mut Self {
        std::os::unix::fs::OpenOptionsExt::custom_flags(&mut self.system, flags);
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_packed_folder_reads_as_the_folder() {
        let dir = std::env::temp_dir().join(format!("horizon-packed-{}", std::process::id()));
        sys::create_dir_all(&dir).unwrap();
        let root = dir.join("data");
        let mut pack = Vec::new();
        let files = [
            ("a.json", "1"),
            ("b/c.txt", "two"),
            ("b/d/e.txt", ""),
            ("b.txt", "x"),
        ];
        for (name, data) in files {
            for part in [name, data] {
                pack.extend((part.len() as u32).to_le_bytes());
                pack.extend(part.as_bytes());
            }
        }
        sys::write(dir.join("data.bin"), pack).unwrap();
        assert_eq!(mount_packed(&root).unwrap(), Some(4));
        let names = |p: &Path| -> Vec<String> {
            let mut v: Vec<_> = read_dir(p)
                .unwrap()
                .map(|e| e.unwrap().file_name().into_string().unwrap())
                .collect();
            v.sort();
            v
        };
        assert_eq!(names(&root), ["a.json", "b", "b.txt"]);
        assert_eq!(names(&root.join("b")), ["c.txt", "d"]);
        assert_eq!(read_to_string(root.join("b/./d/../c.txt")).unwrap(), "two");
        assert!(metadata(root.join("b/d")).unwrap().is_dir());
        assert_eq!(metadata(root.join("b/c.txt")).unwrap().len(), 3);
        assert!(metadata(root.join("b/c.txt")).unwrap().modified().is_ok());
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            assert_eq!(metadata(root.join("b/c.txt")).unwrap().size(), 3);
        }
        let missing = read(root.join("b/x")).unwrap_err();
        assert_eq!(missing.kind(), io::ErrorKind::NotFound);
        let mut tail = String::new();
        let mut f = File::open(root.join("b/c.txt")).unwrap();
        f.seek(SeekFrom::Start(1)).unwrap();
        f.read_to_string(&mut tail).unwrap();
        assert_eq!(tail, "wo");
        // Beside it, the system's files.
        write(dir.join("data2"), "y").unwrap();
        assert_eq!(read(dir.join("data2")).unwrap(), b"y");
        assert!(copy(root.join("a.json"), dir.join("a")).is_ok());
        assert_eq!(read(dir.join("a")).unwrap(), b"1");
        sys::remove_dir_all(&dir).unwrap();
    }
}
