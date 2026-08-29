use crate::{
    contract::{CliRequest, Operation, RequestLimits},
    error::CspError,
};
use std::{fs::File, path::Path};

const CLIP_MAGIC: &[u8; 8] = b"CSFCHUNK";

/// 検査済みの原本を、パス名ではなく固定済みファイル記述子で保持する。
/// これにより検査後の symlink/rename 差替えで別ファイルを読まない。
#[cfg(unix)]
#[derive(Debug)]
pub struct ValidatedInput {
    document: File,
    cache: Option<CacheCapability>,
    pub limits: RequestLimits,
}

#[cfg(not(unix))]
#[derive(Debug)]
pub struct ValidatedInput {
    pub limits: RequestLimits,
}

impl ValidatedInput {
    #[cfg(unix)]
    pub fn duplicate_document(&self) -> Result<File, CspError> {
        use std::io::{Seek, SeekFrom};
        let mut file = self.document.try_clone().map_err(|_| CspError::path_not_found())?;
        file.seek(SeekFrom::Start(0))
            .map_err(|_| CspError::path_not_found())?;
        Ok(file)
    }

    #[cfg(not(unix))]
    pub fn duplicate_document(&self) -> Result<File, CspError> {
        Err(CspError::platform_unsupported())
    }

    #[cfg(unix)]
    pub fn document_size(&self) -> Result<u64, CspError> {
        self.document
            .metadata()
            .map(|metadata| metadata.len())
            .map_err(|_| CspError::path_not_found())
    }

    #[cfg(not(unix))]
    pub fn document_size(&self) -> Result<u64, CspError> {
        Err(CspError::platform_unsupported())
    }

    #[cfg(unix)]
    pub fn store_thumbnail(&self, bytes: &[u8]) -> Result<String, CspError> {
        let cache = self
            .cache
            .as_ref()
            .ok_or_else(CspError::cache_directory_required)?;
        cache.store_thumbnail(bytes)
    }

    #[cfg(not(unix))]
    pub fn store_thumbnail(&self, _bytes: &[u8]) -> Result<String, CspError> {
        Err(CspError::platform_unsupported())
    }
}

#[cfg(unix)]
mod descriptors {
    use super::*;
    use rustix::{
        fd::OwnedFd,
        fs::{fstat, mkdirat, open, openat, Mode, OFlags},
        io::Errno,
    };
    #[cfg(target_os = "macos")]
    use rustix::fs::{readlinkat, statat, AtFlags, FileType};
    use sha2::{Digest, Sha256};
    use std::{
        ffi::{OsStr, OsString},
        fs,
        io::{Read, Seek, SeekFrom, Write},
        path::{Component, PathBuf},
    };

    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    struct DirectoryIdentity {
        device: u64,
        inode: u64,
    }

    /// パスを再解決せずに子を開くための directory capability。
    #[derive(Debug)]
    struct DirectoryCapability {
        fd: OwnedFd,
        identity: DirectoryIdentity,
    }

    impl DirectoryCapability {
        fn from_fd(fd: OwnedFd) -> Result<Self, CspError> {
            Self::from_fd_errno(fd).map_err(|_| CspError::invalid_cache_directory())
        }

        fn from_fd_errno(fd: OwnedFd) -> Result<Self, Errno> {
            let stat = fstat(&fd)?;
            Ok(Self {
                fd,
                identity: DirectoryIdentity {
                    device: stat.st_dev as u64,
                    inode: stat.st_ino as u64,
                },
            })
        }

        /// 同じ directory を指す FD を複製し、保持中の capability を消費しない。
        fn try_clone(&self) -> Result<Self, CspError> {
            let fd = self
                .fd
                .try_clone()
                .map_err(|_| CspError::invalid_cache_directory())?;
            Self::from_fd(fd)
        }

        fn open_existing_child(&self, name: &OsStr) -> Result<Self, CspError> {
            self.open_existing_child_errno(name)
                .map_err(|_| CspError::invalid_cache_directory())
        }

        /// cache の既存祖先探索では NOENT だけを安全に分岐するため Errno を保つ。
        fn open_existing_child_errno(&self, name: &OsStr) -> Result<Self, Errno> {
            let fd = openat(&self.fd, name, directory_flags(), Mode::empty())?;
            Self::from_fd_errno(fd)
        }

        fn create_or_open_child(&self, name: &OsStr) -> Result<Self, CspError> {
            match openat(&self.fd, name, directory_flags(), Mode::empty()) {
                Ok(fd) => Self::from_fd(fd),
                Err(error) if error == Errno::NOENT => {
                    match mkdirat(&self.fd, name, Mode::RWXU) {
                        Ok(()) | Err(Errno::EXIST) => {}
                        Err(_) => return Err(CspError::invalid_cache_directory()),
                    }
                    let fd = openat(&self.fd, name, directory_flags(), Mode::empty())
                        .map_err(|_| CspError::invalid_cache_directory())?;
                    Self::from_fd(fd)
                }
                Err(_) => Err(CspError::invalid_cache_directory()),
            }
        }
    }

    #[derive(Debug)]
    pub(super) struct CacheCapability {
        /// 検証時に固定した、cache root の既存祖先 directory capability。
        /// 保存時にはこの FD からの相対操作だけを行い、cache pathname を再走査しない。
        parent: DirectoryCapability,
        cache_components: Vec<OsString>,
        document_parent: DirectoryIdentity,
    }

    #[derive(Debug)]
    struct CacheTraversalStart {
        /// `/` または検証済み macOS system alias target を指す保持 FD。
        directory: DirectoryCapability,
        /// `directory` から `openat(..., O_NOFOLLOW)` で辿る残り component。
        remaining_components: Vec<OsString>,
    }

    impl CacheCapability {
        pub(super) fn store_thumbnail(&self, bytes: &[u8]) -> Result<String, CspError> {
            self.store_thumbnail_with_after_open(bytes, || {})
        }

        #[cfg(test)]
        fn store_thumbnail_after_open(
            &self,
            bytes: &[u8],
            after_thumbnail_directory_open: impl FnOnce(),
        ) -> Result<String, CspError> {
            self.store_thumbnail_with_after_open(bytes, after_thumbnail_directory_open)
        }

        /// final file は、固定済み thumbnails directory FD に対してだけ開く。
        fn store_thumbnail_with_after_open(
            &self,
            bytes: &[u8],
            after_thumbnail_directory_open: impl FnOnce(),
        ) -> Result<String, CspError> {
            // cache root / thumbnails は preview の検証後、保存直前まで作らない。
            // ただし root の到達は検証時に固定した parent FD からだけ行う。
            let root = self
                .open_or_create_cache_directory()
                .map_err(|_| CspError::cache_write_failed())?;
            let thumbnails = root
                .create_or_open_child(OsStr::new("thumbnails"))
                .map_err(|_| CspError::cache_write_failed())?;
            // テストではここで pathname を差替えても、以後は thumbnails.fd だけを使う。
            after_thumbnail_directory_open();
            let cache_key = content_address(bytes);
            let file_name = format!("{cache_key}.png");

            match openat(
                &thumbnails.fd,
                file_name.as_str(),
                OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::RUSR | Mode::WUSR,
            ) {
                Ok(fd) => {
                    let mut output = File::from(fd);
                    output
                        .write_all(bytes)
                        .and_then(|_| output.sync_all())
                        .map_err(|_| CspError::cache_write_failed())?;
                    Ok(cache_key)
                }
                Err(error) if error == Errno::EXIST => {
                    ensure_cached_thumbnail(&thumbnails, &file_name, bytes)?;
                    Ok(cache_key)
                }
                Err(_) => Err(CspError::cache_write_failed()),
            }
        }

        fn open_or_create_cache_directory(&self) -> Result<DirectoryCapability, CspError> {
            let mut current = self.parent.try_clone()?;
            for component in &self.cache_components {
                // 原本隣接の未存在子を作らないため、固定した親 capability を都度照合する。
                if current.identity == self.document_parent {
                    return Err(CspError::adjacent_cache_directory());
                }
                current = current.create_or_open_child(component)?;
                if current.identity == self.document_parent {
                    return Err(CspError::adjacent_cache_directory());
                }
            }
            Ok(current)
        }
    }

    pub(super) fn validate_input_unix(request: &CliRequest) -> Result<ValidatedInput, CspError> {
        request.validate_protocol()?;
        let requested_path = Path::new(&request.path);
        if !requested_path.is_absolute() {
            return Err(CspError::path_must_be_absolute());
        }

        // canonical path は許可 root 選択だけに使い、読取りには使わない。
        let canonical_document = fs::canonicalize(requested_path).map_err(|_| CspError::path_not_found())?;
        if !has_clip_extension(&canonical_document) {
            return Err(CspError::unsupported_extension());
        }
        let allowed_roots = canonical_allowed_roots(&request.allowed_roots)?;
        let allowed_root = allowed_roots
            .iter()
            .find(|root| canonical_document.starts_with(root))
            .ok_or_else(CspError::path_outside_allowed_root)?;
        let relative_document = canonical_document
            .strip_prefix(allowed_root)
            .map_err(|_| CspError::path_outside_allowed_root())?;

        let allowed_capability = open_absolute_directory(allowed_root)?;
        let (mut document, document_parent) = open_document_beneath(allowed_capability, relative_document)?;
        let metadata = document.metadata().map_err(|_| CspError::path_not_found())?;
        if !metadata.is_file() {
            return Err(CspError::not_regular_file());
        }
        if metadata.len() > request.limits.max_file_bytes {
            return Err(CspError::file_too_large());
        }
        validate_magic(&mut document)?;
        document
            .seek(SeekFrom::Start(0))
            .map_err(|_| CspError::path_not_found())?;

        let cache = if request.operation == Operation::GetThumbnail {
            request
                .cache_dir
                .as_deref()
                .map(|raw| prepare_cache_directory(raw, document_parent.identity))
                .transpose()?
        } else {
            None
        };

        Ok(ValidatedInput {
            document,
            cache,
            limits: request.limits.clone(),
        })
    }

    fn directory_flags() -> OFlags {
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC
    }

    fn absolute_components(path: &Path) -> Result<Vec<OsString>, CspError> {
        if !path.is_absolute() {
            return Err(CspError::invalid_cache_directory());
        }
        path.components()
            .filter_map(|component| match component {
                Component::RootDir => None,
                Component::Normal(component) => Some(Ok(component.to_os_string())),
                _ => Some(Err(CspError::invalid_cache_directory())),
            })
            .collect()
    }

    fn open_absolute_directory(path: &Path) -> Result<DirectoryCapability, CspError> {
        let root_fd = open("/", directory_flags(), Mode::empty())
            .map_err(|_| CspError::invalid_allowed_root())?;
        let mut current = DirectoryCapability::from_fd(root_fd).map_err(|_| CspError::invalid_allowed_root())?;
        for component in absolute_components(path).map_err(|_| CspError::invalid_allowed_root())? {
            current = current
                .open_existing_child(&component)
                .map_err(|_| CspError::invalid_allowed_root())?;
        }
        Ok(current)
    }

    fn open_document_beneath(
        mut parent: DirectoryCapability,
        relative: &Path,
    ) -> Result<(File, DirectoryCapability), CspError> {
        let components = relative_components(relative)?;
        let (file_name, parent_components) = components
            .split_last()
            .ok_or_else(CspError::path_not_found)?;
        for component in parent_components {
            parent = parent
                .open_existing_child(component)
                .map_err(|_| CspError::path_not_found())?;
        }
        let fd = openat(
            &parent.fd,
            file_name,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(|_| CspError::path_not_found())?;
        Ok((File::from(fd), parent))
    }

    fn relative_components(path: &Path) -> Result<Vec<OsString>, CspError> {
        path.components()
            .map(|component| match component {
                Component::Normal(component) => Ok(component.to_os_string()),
                _ => Err(CspError::path_not_found()),
            })
            .collect()
    }

    /// `/` の capability から component ごとに `openat(..., NOFOLLOW)` でたどる。
    /// 存在しない最初の component より下は、その時点で保持した FD だけから作成する。
    /// pathname の canonicalize / 再 open をしないため、検証と保存の間の rename 差替え先へ書かない。
    fn prepare_cache_directory(
        raw_cache_root: &str,
        document_parent: DirectoryIdentity,
    ) -> Result<CacheCapability, CspError> {
        prepare_cache_directory_with_after_existing_ancestor_open(
            raw_cache_root,
            document_parent,
            || {},
        )
    }

    #[cfg(test)]
    fn prepare_cache_directory_after_existing_ancestor_open(
        raw_cache_root: &str,
        document_parent: DirectoryIdentity,
        after_existing_ancestor_open: impl FnOnce(),
    ) -> Result<CacheCapability, CspError> {
        prepare_cache_directory_with_after_existing_ancestor_open(
            raw_cache_root,
            document_parent,
            after_existing_ancestor_open,
        )
    }

    fn prepare_cache_directory_with_after_existing_ancestor_open(
        raw_cache_root: &str,
        document_parent: DirectoryIdentity,
        after_existing_ancestor_open: impl FnOnce(),
    ) -> Result<CacheCapability, CspError> {
        let components = absolute_components(Path::new(raw_cache_root))?;
        if components.is_empty() {
            return Err(CspError::invalid_cache_directory());
        }

        let root_fd = open("/", directory_flags(), Mode::empty())
            .map_err(|_| CspError::invalid_cache_directory())?;
        let root = DirectoryCapability::from_fd(root_fd)?;
        let start = cache_traversal_start(root, components)?;
        prepare_cache_directory_from_traversal_start(
            start,
            document_parent,
            after_existing_ancestor_open,
        )
    }

    fn prepare_cache_directory_from_traversal_start(
        start: CacheTraversalStart,
        document_parent: DirectoryIdentity,
        after_existing_ancestor_open: impl FnOnce(),
    ) -> Result<CacheCapability, CspError> {
        let CacheTraversalStart {
            directory: mut current,
            remaining_components,
        } = start;
        if current.identity == document_parent {
            return Err(CspError::adjacent_cache_directory());
        }

        for (index, component) in remaining_components.iter().enumerate() {
            match current.open_existing_child_errno(component) {
                Ok(child) => {
                    current = child;
                    // document parent そのもの、またはその子孫へ cache を置くことを capability identity で拒否する。
                    if current.identity == document_parent {
                        return Err(CspError::adjacent_cache_directory());
                    }
                }
                Err(Errno::NOENT) => {
                    // この FD が最初から固定される既存祖先。以後は raw pathname を再探索しない。
                    after_existing_ancestor_open();
                    return Ok(CacheCapability {
                        parent: current,
                        cache_components: remaining_components[index..].to_vec(),
                        document_parent,
                    });
                }
                // O_NOFOLLOW により cache path 中の symlink を含む異常 component は fail-close。
                Err(_) => return Err(CspError::invalid_cache_directory()),
            }
        }

        // cache root 自体が既存なら、その directory FD を capability として保持する。
        after_existing_ancestor_open();
        Ok(CacheCapability {
            parent: current,
            cache_components: Vec::new(),
            document_parent,
        })
    }

    #[cfg(target_os = "macos")]
    fn cache_traversal_start(
        root: DirectoryCapability,
        components: Vec<OsString>,
    ) -> Result<CacheTraversalStart, CspError> {
        resolve_macos_system_alias_start_with_owner(root, components, 0)
    }

    #[cfg(not(target_os = "macos"))]
    fn cache_traversal_start(
        root: DirectoryCapability,
        components: Vec<OsString>,
    ) -> Result<CacheTraversalStart, CspError> {
        Ok(CacheTraversalStart {
            directory: root,
            remaining_components: components,
        })
    }

    #[cfg(target_os = "macos")]
    fn resolve_macos_system_alias_start_with_owner(
        root: DirectoryCapability,
        components: Vec<OsString>,
        required_owner: u32,
    ) -> Result<CacheTraversalStart, CspError> {
        let Some(alias) = components.first().map(OsString::as_os_str) else {
            return Ok(CacheTraversalStart {
                directory: root,
                remaining_components: components,
            });
        };
        let expected_target = if alias == OsStr::new("tmp") {
            b"private/tmp".as_slice()
        } else if alias == OsStr::new("var") {
            b"private/var".as_slice()
        } else {
            return Ok(CacheTraversalStart {
                directory: root,
                remaining_components: components,
            });
        };

        let link_stat = statat(&root.fd, alias, AtFlags::SYMLINK_NOFOLLOW)
            .map_err(|_| CspError::invalid_cache_directory())?;
        if FileType::from_raw_mode(link_stat.st_mode) != FileType::Symlink
            || link_stat.st_uid != required_owner
        {
            return Err(CspError::invalid_cache_directory());
        }
        let target = readlinkat(&root.fd, alias, Vec::<u8>::new())
            .map_err(|_| CspError::invalid_cache_directory())?;
        if target.as_bytes() != expected_target {
            return Err(CspError::invalid_cache_directory());
        }

        // alias 自体を追従せず、root-owned な /private と target directory を no-follow で確認する。
        // target FD はここで返し、以後 target pathname を再 open しない。
        let private = root
            .open_existing_child_errno(OsStr::new("private"))
            .map_err(|_| CspError::invalid_cache_directory())?;
        let target_directory = private
            .open_existing_child_errno(alias)
            .map_err(|_| CspError::invalid_cache_directory())?;
        if !is_trusted_alias_parent_directory(&private, required_owner)?
            || !is_owned_directory(&target_directory, required_owner)?
        {
            return Err(CspError::invalid_cache_directory());
        }

        Ok(CacheTraversalStart {
            directory: target_directory,
            remaining_components: components.into_iter().skip(1).collect(),
        })
    }

    #[cfg(target_os = "macos")]
    fn is_trusted_alias_parent_directory(
        directory: &DirectoryCapability,
        required_owner: u32,
    ) -> Result<bool, CspError> {
        let stat = fstat(&directory.fd).map_err(|_| CspError::invalid_cache_directory())?;
        Ok(FileType::from_raw_mode(stat.st_mode) == FileType::Directory
            && stat.st_uid == required_owner
            && stat.st_mode & 0o022 == 0)
    }

    #[cfg(target_os = "macos")]
    fn is_owned_directory(
        directory: &DirectoryCapability,
        required_owner: u32,
    ) -> Result<bool, CspError> {
        let stat = fstat(&directory.fd).map_err(|_| CspError::invalid_cache_directory())?;
        Ok(FileType::from_raw_mode(stat.st_mode) == FileType::Directory && stat.st_uid == required_owner)
    }

    fn ensure_cached_thumbnail(
        thumbnails: &DirectoryCapability,
        file_name: &str,
        expected_bytes: &[u8],
    ) -> Result<(), CspError> {
        let fd = openat(
            &thumbnails.fd,
            file_name,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(|_| CspError::cache_integrity_failed())?;
        let mut file = File::from(fd);
        let metadata = file
            .metadata()
            .map_err(|_| CspError::cache_integrity_failed())?;
        if !metadata.is_file() || metadata.len() != expected_bytes.len() as u64 {
            return Err(CspError::cache_integrity_failed());
        }
        let mut actual_bytes = Vec::with_capacity(expected_bytes.len());
        file.read_to_end(&mut actual_bytes)
            .map_err(|_| CspError::cache_integrity_failed())?;
        if content_address(&actual_bytes) != content_address(expected_bytes) {
            return Err(CspError::cache_integrity_failed());
        }
        Ok(())
    }

    fn canonical_allowed_roots(raw_roots: &[String]) -> Result<Vec<PathBuf>, CspError> {
        raw_roots
            .iter()
            .map(|raw_root| {
                let root = Path::new(raw_root);
                if !root.is_absolute() {
                    return Err(CspError::invalid_allowed_root());
                }
                let canonical = fs::canonicalize(root).map_err(|_| CspError::invalid_allowed_root())?;
                let metadata = fs::metadata(&canonical).map_err(|_| CspError::invalid_allowed_root())?;
                if !metadata.is_dir() || canonical.parent().is_none() {
                    return Err(CspError::invalid_allowed_root());
                }
                Ok(canonical)
            })
            .collect()
    }

    fn validate_magic(file: &mut File) -> Result<(), CspError> {
        let mut magic = [0_u8; CLIP_MAGIC.len()];
        file.read_exact(&mut magic)
            .map_err(|_| CspError::invalid_magic())?;
        if magic != *CLIP_MAGIC {
            return Err(CspError::invalid_magic());
        }
        Ok(())
    }

    fn content_address(bytes: &[u8]) -> String {
        Sha256::digest(bytes)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use crate::contract::{CliRequest, Operation, RequestLimits};
        use std::{fs, io::Read, os::unix::fs::symlink, process};
        #[cfg(target_os = "macos")]
        use std::os::unix::fs::PermissionsExt;

        fn temporary_directory(name: &str) -> PathBuf {
            // /tmp や /var が symlink でも、cache path は component ごとの NOFOLLOW を維持する。
            let temporary_root = fs::canonicalize(std::env::temp_dir()).expect("canonical temporary directory");
            let path = temporary_root.join(format!("csp-document-cli-safety-{name}-{}", process::id()));
            fs::create_dir_all(&path).expect("temporary directory");
            path
        }

        #[cfg(target_os = "macos")]
        fn macos_tmp_alias_base(name: &str) -> (PathBuf, PathBuf) {
            let name = format!("csp-document-cli-system-alias-{name}-{}", process::id());
            let alias_base = PathBuf::from("/tmp").join(&name);
            let private_base = PathBuf::from("/private/tmp").join(name);
            fs::create_dir_all(&private_base).expect("private tmp test directory");
            (alias_base, private_base)
        }

        #[cfg(target_os = "macos")]
        fn synthetic_document(base: &Path) -> (PathBuf, PathBuf) {
            let allowed = base.join("allowed");
            fs::create_dir_all(&allowed).expect("allowed");
            let document = allowed.join("test.clip");
            fs::write(&document, b"CSFCHUNKfixture").expect("document");
            (document, allowed)
        }

        fn request(operation: Operation, document: &Path, allowed: &Path, cache: &Path) -> CliRequest {
            CliRequest {
                schema_version: "1.0".to_owned(),
                operation,
                path: document.to_string_lossy().into_owned(),
                allowed_roots: vec![allowed.to_string_lossy().into_owned()],
                cache_dir: (operation == Operation::GetThumbnail)
                    .then(|| cache.to_string_lossy().into_owned()),
                limits: RequestLimits { max_file_bytes: 1_048_576, timeout_ms: 1_000, max_output_bytes: 1_048_576 },
                cursor: None,
                limit: None,
            }
        }

        #[test]
        fn adjacent_missing_cache_is_rejected_before_any_directory_is_created() {
            let base = temporary_directory("adjacent-reject");
            let allowed = base.join("allowed");
            fs::create_dir_all(&allowed).expect("allowed");
            let document = allowed.join("test.clip");
            fs::write(&document, b"CSFCHUNKfixture").expect("document");
            let rejected = allowed.join("rejected-cache");
            let error = validate_input_unix(&request(Operation::GetThumbnail, &document, &allowed, &rejected))
                .expect_err("adjacent cache must fail");
            assert_eq!(error.code, "CACHE_ADJACENT_TO_DOCUMENT");
            assert!(!rejected.exists(), "rejected cache path must not be created");
        }

        #[test]
        fn document_handle_is_not_reopened_after_pathname_is_replaced() {
            let base = temporary_directory("document-race");
            let allowed = base.join("allowed");
            let outside = base.join("outside");
            fs::create_dir_all(&allowed).expect("allowed");
            fs::create_dir_all(&outside).expect("outside");
            let document = allowed.join("test.clip");
            fs::write(&document, b"CSFCHUNKoriginal").expect("document");
            let outside_document = outside.join("other.clip");
            fs::write(&outside_document, b"CSFCHUNKoutside").expect("outside document");
            let input = validate_input_unix(&request(Operation::Inspect, &document, &allowed, &base.join("cache")))
                .expect("validated input");
            fs::rename(&document, allowed.join("held.clip")).expect("rename original");
            symlink(&outside_document, &document).expect("replace pathname with symlink");
            let mut reader = input.duplicate_document().expect("fixed descriptor");
            let mut bytes = Vec::new();
            reader.read_to_end(&mut bytes).expect("read fixed descriptor");
            assert_eq!(bytes, b"CSFCHUNKoriginal");
        }

        #[test]
        fn cache_parent_capability_keeps_writes_out_of_a_regular_directory_replacement() {
            let base = temporary_directory("cache-race");
            let allowed = base.join("allowed");
            let cache = base.join("cache");
            fs::create_dir_all(&allowed).expect("allowed");
            fs::create_dir_all(&cache).expect("cache");
            let document = allowed.join("test.clip");
            fs::write(&document, b"CSFCHUNKfixture").expect("document");
            let input = validate_input_unix(&request(Operation::GetThumbnail, &document, &allowed, &cache))
                .expect("validated input");
            let held_cache = base.join("cache-held");
            fs::rename(&cache, &held_cache).expect("move cache after validation");
            fs::create_dir(&cache).expect("replace cache pathname with a regular directory");
            let bytes = b"synthetic-preview";
            let expected_key = content_address(bytes);
            let cache_key = input
                .store_thumbnail(b"synthetic-preview")
                .expect("fixed cache parent capability must keep using the original directory");
            assert_eq!(cache_key, expected_key);
            assert_eq!(
                fs::read(held_cache.join("thumbnails").join(format!("{cache_key}.png")))
                    .expect("held cache output"),
                bytes,
            );
            assert!(
                !cache.join("thumbnails").join(format!("{cache_key}.png")).exists(),
                "replacement directory must not receive a cache write"
            );
        }

        #[test]
        fn cache_validation_keeps_existing_ancestor_fd_when_cache_path_is_replaced() {
            let base = temporary_directory("cache-validation-race");
            let allowed = base.join("allowed");
            let cache = base.join("cache");
            fs::create_dir_all(&allowed).expect("allowed");
            fs::create_dir_all(&cache).expect("cache");
            let document = allowed.join("test.clip");
            fs::write(&document, b"CSFCHUNKfixture").expect("document");
            let document_parent = open_absolute_directory(&allowed)
                .expect("document parent capability")
                .identity;
            let held_cache = base.join("cache-held-during-validation");

            // 旧 canonicalize -> pathname reopen の間に相当する位置で pathname を差し替える。
            let cache_capability = prepare_cache_directory_after_existing_ancestor_open(
                cache.to_str().expect("UTF-8 test path"),
                document_parent,
                || {
                    fs::rename(&cache, &held_cache).expect("move original cache");
                    fs::create_dir(&cache).expect("replace cache pathname with a normal directory");
                },
            )
            .expect("the original cache directory capability remains valid");

            let bytes = b"synthetic-preview";
            let cache_key = cache_capability
                .store_thumbnail(bytes)
                .expect("fixed existing ancestor FD must receive the cache write");
            assert_eq!(
                fs::read(held_cache.join("thumbnails").join(format!("{cache_key}.png")))
                    .expect("held cache output"),
                bytes,
            );
            assert!(
                !cache.join("thumbnails").join(format!("{cache_key}.png")).exists(),
                "the replacement cache pathname must never receive a write"
            );
        }

        #[cfg(target_os = "macos")]
        #[test]
        fn macos_tmp_alias_and_private_target_share_a_safe_cache_capability() {
            let (alias_base, private_base) = macos_tmp_alias_base("tmp");
            let (document, allowed) = synthetic_document(&private_base);
            let alias_cache = alias_base.join("cache");
            let private_cache = private_base.join("cache");

            let alias_input = validate_input_unix(&request(
                Operation::GetThumbnail,
                &document,
                &allowed,
                &alias_cache,
            ))
            .expect("/tmp system alias cache is accepted");
            let alias_bytes = b"synthetic-preview-through-tmp";
            let alias_key = alias_input.store_thumbnail(alias_bytes).expect("write through /tmp alias");
            assert_eq!(
                fs::read(private_cache.join("thumbnails").join(format!("{alias_key}.png")))
                    .expect("private tmp cache output"),
                alias_bytes,
            );

            let private_input = validate_input_unix(&request(
                Operation::GetThumbnail,
                &document,
                &allowed,
                &private_cache,
            ))
            .expect("/private/tmp cache is accepted");
            let private_bytes = b"synthetic-preview-through-private-tmp";
            let private_key = private_input
                .store_thumbnail(private_bytes)
                .expect("write through /private/tmp");
            assert_eq!(
                fs::read(private_cache.join("thumbnails").join(format!("{private_key}.png")))
                    .expect("private tmp cache output"),
                private_bytes,
            );
            assert_eq!(
                fs::canonicalize(&alias_cache).expect("canonical alias cache"),
                fs::canonicalize(&private_cache).expect("canonical private cache"),
            );
        }

        #[cfg(target_os = "macos")]
        #[test]
        fn macos_var_folders_alias_and_private_target_share_a_safe_cache_capability() {
            let alias_tmpdir = std::env::temp_dir();
            assert!(
                alias_tmpdir.starts_with(Path::new("/var/folders")),
                "macOS TMPDIR must use the standard /var/folders alias"
            );
            let alias_base = alias_tmpdir.join(format!("csp-document-cli-var-alias-{}", process::id()));
            fs::create_dir_all(&alias_base).expect("var alias test directory");
            let private_base = fs::canonicalize(&alias_base).expect("private var test directory");
            let (document, allowed) = synthetic_document(&private_base);
            let alias_cache = alias_base.join("cache");
            let private_cache = private_base.join("cache");

            let alias_input = validate_input_unix(&request(
                Operation::GetThumbnail,
                &document,
                &allowed,
                &alias_cache,
            ))
            .expect("/var/folders cache is accepted");
            let alias_bytes = b"synthetic-preview-through-var";
            let alias_key = alias_input.store_thumbnail(alias_bytes).expect("write through /var alias");
            assert_eq!(
                fs::read(private_cache.join("thumbnails").join(format!("{alias_key}.png")))
                    .expect("private var cache output"),
                alias_bytes,
            );

            let private_input = validate_input_unix(&request(
                Operation::GetThumbnail,
                &document,
                &allowed,
                &private_cache,
            ))
            .expect("/private/var/folders cache is accepted");
            let private_bytes = b"synthetic-preview-through-private-var";
            let private_key = private_input
                .store_thumbnail(private_bytes)
                .expect("write through /private/var");
            assert_eq!(
                fs::read(private_cache.join("thumbnails").join(format!("{private_key}.png")))
                    .expect("private var cache output"),
                private_bytes,
            );
            assert_eq!(
                fs::canonicalize(&alias_cache).expect("canonical alias cache"),
                fs::canonicalize(&private_cache).expect("canonical private cache"),
            );
        }

        #[cfg(target_os = "macos")]
        #[test]
        fn macos_system_alias_capability_keeps_writes_out_of_a_replacement_subtree() {
            let (alias_base, private_base) = macos_tmp_alias_base("replacement");
            let (_document, allowed) = synthetic_document(&private_base);
            let alias_cache = alias_base.join("cache");
            let private_cache = private_base.join("cache");
            fs::create_dir_all(&private_cache).expect("private cache");
            let document_parent = open_absolute_directory(&allowed)
                .expect("document parent capability")
                .identity;
            let held_cache = private_base.join("cache-held-after-alias-rewrite");

            let cache_capability = prepare_cache_directory_after_existing_ancestor_open(
                alias_cache.to_str().expect("UTF-8 test path"),
                document_parent,
                || {
                    fs::rename(&private_cache, &held_cache).expect("move original cache");
                    fs::create_dir(&private_cache).expect("replace cache pathname with a normal directory");
                },
            )
            .expect("fixed /private/tmp capability remains valid after alias rewrite");

            let bytes = b"synthetic-preview-through-system-alias-race";
            let cache_key = cache_capability
                .store_thumbnail(bytes)
                .expect("fixed target subtree FD receives the cache write");
            assert_eq!(
                fs::read(held_cache.join("thumbnails").join(format!("{cache_key}.png")))
                    .expect("held cache output"),
                bytes,
            );
            assert!(
                !private_cache.join("thumbnails").join(format!("{cache_key}.png")).exists(),
                "replacement subtree must never receive a cache write"
            );
        }

        #[cfg(target_os = "macos")]
        #[test]
        fn verified_system_alias_target_fd_survives_target_directory_replacement() {
            // 実際の /private/tmp は利用者権限で rename できないため、同じ alias 形状を
            // 制御可能な fixture root に作る。実 system alias の root 所有確認は上の
            // /tmp・/var/folders 互換テストで行い、ここでは保持 FD の性質を検証する。
            let base = temporary_directory("system-alias-target-fd");
            let private = base.join("private");
            let target = private.join("tmp");
            let alias = base.join("tmp");
            fs::create_dir_all(&target).expect("synthetic alias target");
            fs::set_permissions(&private, fs::Permissions::from_mode(0o755))
                .expect("trusted synthetic alias parent");
            fs::set_permissions(&target, fs::Permissions::from_mode(0o1777))
                .expect("writable synthetic alias target");
            symlink("private/tmp", &alias).expect("synthetic fixed alias");

            let (_document, allowed) = synthetic_document(&base);
            let document_parent = open_absolute_directory(&allowed)
                .expect("document parent capability")
                .identity;
            let root = open_absolute_directory(&base).expect("synthetic alias root capability");
            let fixture_owner = fstat(&root.fd).expect("synthetic root stat").st_uid;
            let start = resolve_macos_system_alias_start_with_owner(
                root,
                vec![OsString::from("tmp"), OsString::from("cache")],
                fixture_owner,
            )
            .expect("verified alias target capability");
            assert_eq!(start.remaining_components, vec![OsString::from("cache")]);

            // target FD の検証直後に pathname 側を attacker-writable な通常 directory と置換する。
            let held_target = private.join("tmp-held-after-verification");
            fs::rename(&target, &held_target).expect("move verified target directory");
            fs::create_dir(&target).expect("replacement target directory");
            fs::set_permissions(&target, fs::Permissions::from_mode(0o777))
                .expect("attacker-writable replacement target");
            assert_ne!(
                fs::metadata(&target)
                    .expect("replacement metadata")
                    .permissions()
                    .mode()
                    & 0o022,
                0,
                "replacement target is writable by a non-owner"
            );

            let cache_capability = prepare_cache_directory_from_traversal_start(
                start,
                document_parent,
                || {},
            )
            .expect("retained target FD remains the traversal start");
            let bytes = b"synthetic-preview-through-held-system-alias-target";
            let cache_key = cache_capability
                .store_thumbnail(bytes)
                .expect("write through held target capability");
            assert_eq!(
                fs::read(
                    held_target
                        .join("cache")
                        .join("thumbnails")
                        .join(format!("{cache_key}.png")),
                )
                .expect("held target cache output"),
                bytes,
            );
            assert!(
                !target
                    .join("cache")
                    .join("thumbnails")
                    .join(format!("{cache_key}.png"))
                    .exists(),
                "attacker-writable replacement target must remain unreachable"
            );
        }

        #[cfg(not(target_os = "macos"))]
        #[test]
        fn non_macos_keeps_tmp_as_an_ordinary_nofollow_component() {
            let root = open_absolute_directory(Path::new("/")).expect("root capability");
            let start = cache_traversal_start(
                root,
                vec![OsString::from("tmp"), OsString::from("cache")],
            )
            .expect("non-macOS traversal start");
            assert_eq!(
                start.remaining_components,
                vec![OsString::from("tmp"), OsString::from("cache")]
            );
        }

        #[test]
        fn cache_path_symlink_component_fails_closed() {
            let base = temporary_directory("cache-symlink-reject");
            let allowed = base.join("allowed");
            let target = base.join("cache-target");
            let cache_link = base.join("cache-link");
            fs::create_dir_all(&allowed).expect("allowed");
            fs::create_dir_all(&target).expect("cache target");
            let document = allowed.join("test.clip");
            fs::write(&document, b"CSFCHUNKfixture").expect("document");
            symlink(&target, &cache_link).expect("cache symlink");

            let error = validate_input_unix(&request(
                Operation::GetThumbnail,
                &document,
                &allowed,
                &cache_link,
            ))
            .expect_err("cache symlink component must fail closed");
            assert_eq!(error.code, "INVALID_CACHE_DIRECTORY");
            assert!(
                !target.join("thumbnails").exists(),
                "the symlink target must not receive a cache directory"
            );
        }

        #[test]
        fn thumbnail_parent_replacement_before_capability_open_fails_closed() {
            let base = temporary_directory("thumbnail-parent-reject");
            let allowed = base.join("allowed");
            let cache = base.join("cache");
            let replacement = base.join("replacement");
            fs::create_dir_all(&allowed).expect("allowed");
            fs::create_dir_all(cache.join("thumbnails")).expect("thumbnails");
            fs::create_dir_all(&replacement).expect("replacement");
            let document = allowed.join("test.clip");
            fs::write(&document, b"CSFCHUNKfixture").expect("document");
            let input = validate_input_unix(&request(Operation::GetThumbnail, &document, &allowed, &cache))
                .expect("validated input");
            let thumbnail_path = cache.join("thumbnails");
            fs::rename(&thumbnail_path, cache.join("thumbnails-held")).expect("move original thumbnails");
            symlink(&replacement, &thumbnail_path).expect("replace thumbnails pathname");
            let cache_key = content_address(b"synthetic-preview");

            let error = input
                .store_thumbnail(b"synthetic-preview")
                .expect_err("replacement parent must fail before a directory FD is opened");
            assert_eq!(error.code, "CACHE_WRITE_FAILED");
            assert!(
                !replacement.join(format!("{cache_key}.png")).exists(),
                "replacement directory must not receive a cache write"
            );
        }

        #[test]
        fn thumbnail_parent_replacement_after_capability_open_keeps_writes_outside_the_replacement() {
            let base = temporary_directory("thumbnail-parent-race");
            let allowed = base.join("allowed");
            let cache = base.join("cache");
            let replacement = base.join("replacement");
            fs::create_dir_all(&allowed).expect("allowed");
            fs::create_dir_all(cache.join("thumbnails")).expect("thumbnails");
            fs::create_dir_all(&replacement).expect("replacement");
            let document = allowed.join("test.clip");
            fs::write(&document, b"CSFCHUNKfixture").expect("document");
            let input = validate_input_unix(&request(Operation::GetThumbnail, &document, &allowed, &cache))
                .expect("validated input");
            let thumbnail_path = cache.join("thumbnails");
            let held_thumbnail_path = cache.join("thumbnails-held");
            let bytes = b"synthetic-preview";
            let expected_key = content_address(bytes);

            let cache_capability = input.cache.as_ref().expect("cache capability");
            let cache_key = cache_capability
                .store_thumbnail_after_open(bytes, || {
                    fs::rename(&thumbnail_path, &held_thumbnail_path).expect("move original thumbnails");
                    symlink(&replacement, &thumbnail_path).expect("replace thumbnails pathname");
                })
                .expect("fixed thumbnail directory FD accepts the original directory");

            assert_eq!(cache_key, expected_key);
            assert_eq!(
                fs::read(held_thumbnail_path.join(format!("{cache_key}.png"))).expect("held cache output"),
                bytes,
            );
            assert!(
                !replacement.join(format!("{cache_key}.png")).exists(),
                "replacement directory must not receive the cache write"
            );
        }
    }
}

#[cfg(unix)]
use descriptors::CacheCapability;

pub fn validate_input(request: &CliRequest) -> Result<ValidatedInput, CspError> {
    #[cfg(unix)]
    {
        descriptors::validate_input_unix(request)
    }
    #[cfg(not(unix))]
    {
        let _ = request;
        Err(CspError::platform_unsupported())
    }
}

fn has_clip_extension(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("clip"))
}

#[cfg(test)]
mod tests {
    use super::has_clip_extension;
    use std::path::Path;

    #[test]
    fn clip_extension_is_case_insensitive() {
        assert!(has_clip_extension(Path::new("document.CLIP")));
        assert!(!has_clip_extension(Path::new("document.cmc")));
    }
}
