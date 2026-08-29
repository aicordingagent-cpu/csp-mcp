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
            let stat = fstat(&fd).map_err(|_| CspError::invalid_cache_directory())?;
            Ok(Self {
                fd,
                identity: DirectoryIdentity {
                    device: stat.st_dev as u64,
                    inode: stat.st_ino as u64,
                },
            })
        }

        fn open_existing_child(&self, name: &OsStr) -> Result<Self, CspError> {
            let fd = openat(&self.fd, name, directory_flags(), Mode::empty())
                .map_err(|_| CspError::invalid_cache_directory())?;
            Self::from_fd(fd)
        }

        /// 同じ固定 directory をもう一度 capability として開く。pathname は再評価しない。
        fn duplicate(&self) -> Result<Self, CspError> {
            let fd = openat(&self.fd, OsStr::new("."), directory_flags(), Mode::empty())
                .map_err(|_| CspError::invalid_cache_directory())?;
            Self::from_fd(fd)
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
        existing_ancestor: DirectoryCapability,
        missing_components: Vec<OsString>,
        document_parent: DirectoryIdentity,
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
            let root = self
                .open_or_create_root()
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

        /// 検証時に固定した既存ancestor FDからだけ不足componentを辿る。
        fn open_or_create_root(&self) -> Result<DirectoryCapability, CspError> {
            let mut current = self.existing_ancestor.duplicate()?;
            for component in &self.missing_components {
                if current.identity == self.document_parent {
                    return Err(CspError::adjacent_cache_directory());
                }
                current = current.create_or_open_child(component)?;
                if current.identity == self.document_parent {
                    return Err(CspError::adjacent_cache_directory());
                }
            }
            if current.identity == self.document_parent {
                return Err(CspError::adjacent_cache_directory());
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
                .map(|raw| {
                    prepare_cache_directory(
                        raw,
                        document_parent.identity,
                        canonical_document
                            .parent()
                            .ok_or_else(CspError::path_not_found)?,
                    )
                })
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

    fn prepare_cache_directory(
        raw_cache_root: &str,
        document_parent: DirectoryIdentity,
        document_parent_path: &Path,
    ) -> Result<CacheCapability, CspError> {
        // 存在する祖先だけを canonicalize し、未存在の cache 子は後段で capability 経由作成する。
        // これにより macOS のシステム入口 symlink を正規化しても、
        // 原本隣接かどうかの判定より先に cache ディレクトリを作らない。
        let (existing_ancestor, missing_components, cache_root) = open_existing_cache_ancestor(Path::new(raw_cache_root))?;
        let components = absolute_components(&cache_root)?;
        if components.is_empty() {
            return Err(CspError::invalid_cache_directory());
        }
        if cache_root.starts_with(document_parent_path) {
            return Err(CspError::adjacent_cache_directory());
        }
        Ok(CacheCapability {
            existing_ancestor,
            missing_components,
            document_parent,
        })
    }

    /// 検証時に nearest existing ancestor を no-follow FD で固定する。
    fn open_existing_cache_ancestor(
        raw: &Path,
    ) -> Result<(DirectoryCapability, Vec<OsString>, PathBuf), CspError> {
        if !raw.is_absolute() {
            return Err(CspError::invalid_cache_directory());
        }
        let mut candidate = raw.to_path_buf();
        let mut missing = Vec::new();
        loop {
            match fs::symlink_metadata(&candidate) {
                Ok(_) => {
                    let canonical = fs::canonicalize(&candidate)
                        .map_err(|_| CspError::invalid_cache_directory())?;
                    if !fs::metadata(&canonical)
                        .map_err(|_| CspError::invalid_cache_directory())?
                        .is_dir()
                    {
                        return Err(CspError::invalid_cache_directory());
                    }
                    let existing_ancestor = open_absolute_cache_directory(&canonical)?;
                    let missing_components = missing.into_iter().rev().collect::<Vec<_>>();
                    let mut cache_root = canonical;
                    for component in &missing_components {
                        cache_root.push(component);
                    }
                    return Ok((existing_ancestor, missing_components, cache_root));
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    let name = candidate
                        .file_name()
                        .ok_or_else(CspError::invalid_cache_directory)?;
                    missing.push(name.to_os_string());
                    candidate = candidate
                        .parent()
                        .ok_or_else(CspError::invalid_cache_directory)?
                        .to_path_buf();
                }
                Err(_) => return Err(CspError::invalid_cache_directory()),
            }
        }
    }

    /// canonical path を検証時だけ no-follow capability に変換する。
    fn open_absolute_cache_directory(path: &Path) -> Result<DirectoryCapability, CspError> {
        let root_fd = open("/", directory_flags(), Mode::empty())
            .map_err(|_| CspError::invalid_cache_directory())?;
        let mut current = DirectoryCapability::from_fd(root_fd)?;
        for component in absolute_components(path)? {
            current = current.open_existing_child(&component)?;
        }
        Ok(current)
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

        fn temporary_directory(name: &str) -> PathBuf {
            let path = std::env::temp_dir().join(format!("csp-document-cli-safety-{name}-{}", process::id()));
            fs::create_dir_all(&path).expect("temporary directory");
            path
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
        fn cache_root_ordinary_directory_replacement_uses_fixed_ancestor_capability() {
            let base = temporary_directory("cache-root-race");
            let allowed = base.join("allowed");
            let cache_parent = base.join("cache-parent");
            let cache = cache_parent.join("cache");
            fs::create_dir_all(&allowed).expect("allowed");
            fs::create_dir_all(&cache_parent).expect("cache parent");
            let document = allowed.join("test.clip");
            fs::write(&document, b"CSFCHUNKfixture").expect("document");
            let input = validate_input_unix(&request(Operation::GetThumbnail, &document, &allowed, &cache))
                .expect("validated input");
            let held_parent = base.join("cache-parent-held");
            fs::rename(&cache_parent, &held_parent).expect("move cache parent after validation");
            fs::create_dir_all(&cache_parent).expect("replace cache parent pathname with an ordinary directory");
            let bytes = b"synthetic-preview";
            let cache_key = input
                .store_thumbnail(bytes)
                .expect("fixed ancestor capability must use the original cache directory");
            assert_eq!(
                fs::read(held_parent.join("cache/thumbnails").join(format!("{cache_key}.png"))).expect("held cache output"),
                bytes,
            );
            assert!(
                !cache.join("thumbnails").join(format!("{cache_key}.png")).exists(),
                "ordinary replacement directory must not receive the cache write"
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
