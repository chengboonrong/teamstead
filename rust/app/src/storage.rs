//! storage.py: the private object store for payslip PDFs and leave documents,
//! on the local filesystem. Keys resolve under the root as `Path.resolve()` does.
use std::{
    ffi::OsString,
    fs, io,
    path::{Component, Path, PathBuf},
};

#[derive(Debug)]
pub enum StorageError {
    /// storage.py:12 ObjectNotFoundError.
    NotFound,
    /// storage.py:16 InvalidObjectKeyError; uncaught by the domain, so a 500.
    InvalidKey,
    Io(io::Error),
}

impl From<io::Error> for StorageError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// storage.py:20 ObjectStorage, a Protocol with one implementation.
pub type ObjectStorage = LocalPrivateStorage;

/// storage.py:28.
#[derive(Clone, Debug)]
pub struct LocalPrivateStorage {
    root: PathBuf,
}

/// Python's `os.path.realpath(path, strict=False)` for an absolute path:
/// symlinks are followed, `..` is applied after them, missing parts are kept.
/// More than 40 symlinks is an error, as `Path.resolve()` raises on a loop in Python 3.12.
fn realpath(path: &Path) -> io::Result<PathBuf> {
    let mut out = PathBuf::from("/");
    let mut rest: Vec<OsString> = Vec::new();
    let push_parts = |rest: &mut Vec<OsString>, path: &Path| {
        for part in path.components().rev() {
            match part {
                Component::Normal(name) => rest.push(name.to_owned()),
                Component::ParentDir => rest.push("..".into()),
                Component::CurDir | Component::RootDir | Component::Prefix(_) => {}
            }
        }
    };
    push_parts(&mut rest, path);
    let mut hops = 0;
    while let Some(part) = rest.pop() {
        if part == ".." {
            out.pop();
            continue;
        }
        out.push(&part);
        if let Ok(target) = fs::read_link(&out) {
            hops += 1;
            if hops > 40 {
                return Err(io::Error::other(format!(
                    "Symlink loop from {}",
                    out.display()
                )));
            }
            out.pop();
            if target.is_absolute() {
                out = PathBuf::from("/");
            }
            push_parts(&mut rest, &target);
        }
    }
    Ok(out)
}

impl LocalPrivateStorage {
    /// storage.py:31: resolve the root and create it.
    pub fn new(root_dir: &str) -> io::Result<Self> {
        let root = realpath(&std::env::current_dir()?.join(root_dir))?;
        fs::create_dir_all(&root)?;
        Ok(Self { root })
    }

    pub fn root_dir(&self) -> &Path {
        &self.root
    }

    /// storage.py:39 `_safe_path`.
    fn safe_path(&self, key: &str) -> Result<PathBuf, StorageError> {
        if key.is_empty() || key.contains('\0') || key.starts_with('/') || key.starts_with('\\') {
            return Err(StorageError::InvalidKey);
        }
        let candidate = realpath(&self.root.join(key))?;
        if !candidate.starts_with(&self.root) || candidate == self.root {
            return Err(StorageError::InvalidKey);
        }
        Ok(candidate)
    }

    /// storage.py:47; the local store ignores `content_type`.
    pub fn put_bytes(
        &self,
        key: &str,
        data: &[u8],
        _content_type: &str,
    ) -> Result<(), StorageError> {
        let path = self.safe_path(key)?;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(path, data)?;
        Ok(())
    }

    /// Create-only, immutable publication (B4, ADR-121): `data` goes to a synced
    /// temporary file that is then linked under `key` only if `key` is free.
    /// When `key` exists (a retry), its bytes must equal `data`; it is never overwritten.
    pub fn publish_bytes(&self, key: &str, data: &[u8]) -> Result<(), StorageError> {
        let path = self.safe_path(key)?;
        let parent = path.parent().ok_or(StorageError::InvalidKey)?;
        // Every success syncs the directories up to the root, so a key the database
        // references survives power loss, even one an earlier or concurrent call linked.
        let durable = |path: &Path| -> Result<(), StorageError> {
            if fs::read(path)? != data {
                return Err(
                    io::Error::other(format!("{} holds other bytes", path.display())).into(),
                );
            }
            for dir in parent.ancestors().take_while(|d| d.starts_with(&self.root)) {
                fs::File::open(dir)?.sync_all()?;
            }
            Ok(())
        };
        if path.is_file() {
            return durable(&path);
        }
        fs::create_dir_all(parent)?;
        let staged = parent.join(format!(".{}.staged", uuid::Uuid::new_v4()));
        let written = (|| {
            let mut file = fs::File::create_new(&staged)?;
            io::Write::write_all(&mut file, data)?;
            file.sync_all()
        })();
        let linked = written.and_then(|()| fs::hard_link(&staged, &path));
        let _ = fs::remove_file(&staged);
        match linked {
            Err(e) if e.kind() != io::ErrorKind::AlreadyExists => Err(e.into()),
            _ => durable(&path),
        }
    }

    /// storage.py:52.
    pub fn get_bytes(&self, key: &str) -> Result<Vec<u8>, StorageError> {
        let path = self.safe_path(key)?;
        if !path.is_file() {
            return Err(StorageError::NotFound);
        }
        Ok(fs::read(path)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn publication_is_create_only_and_verified() -> Result<(), Box<dyn std::error::Error>> {
        let root = std::env::temp_dir().join(format!("publish-{}", uuid::Uuid::new_v4()));
        let storage = LocalPrivateStorage::new(root.to_str().ok_or("temp dir")?)?;
        let key = "payslips/2026-11/emp-bob/abc.pdf";
        storage
            .publish_bytes(key, b"%PDF-1")
            .map_err(|e| format!("{e:?}"))?;
        // A retry with the same bytes succeeds; other bytes never replace them.
        storage
            .publish_bytes(key, b"%PDF-1")
            .map_err(|e| format!("{e:?}"))?;
        assert!(matches!(
            storage.publish_bytes(key, b"%PDF-2"),
            Err(StorageError::Io(_))
        ));
        assert_eq!(
            storage.get_bytes(key).map_err(|e| format!("{e:?}"))?,
            b"%PDF-1"
        );
        assert_eq!(
            fs::read_dir(root.join("payslips/2026-11/emp-bob"))?.count(),
            1
        );
        assert!(matches!(
            storage.publish_bytes("../x", b"%PDF-"),
            Err(StorageError::InvalidKey)
        ));
        fs::remove_dir_all(root)?;
        Ok(())
    }
}
