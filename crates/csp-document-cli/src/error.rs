#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CspError {
    pub code: &'static str,
    pub message: &'static str,
    pub retryable: bool,
}

impl CspError {
    pub const fn new(code: &'static str, message: &'static str, retryable: bool) -> Self {
        assert!(!code.is_empty(), "CSP error code must not be empty");
        assert!(!message.is_empty(), "CSP error message must not be empty");
        Self {
            code,
            message,
            retryable,
        }
    }

    pub const fn invalid_request() -> Self {
        Self::new(
            "INVALID_REQUEST",
            "The request does not conform to the CSP document CLI contract.",
            false,
        )
    }

    pub const fn allowed_root_required() -> Self {
        Self::new(
            "ALLOWED_ROOT_REQUIRED",
            "At least one allowed document root must be configured.",
            false,
        )
    }

    pub const fn invalid_allowed_root() -> Self {
        Self::new(
            "INVALID_ALLOWED_ROOT",
            "An allowed document root is invalid or unavailable.",
            false,
        )
    }

    pub const fn path_must_be_absolute() -> Self {
        Self::new(
            "PATH_MUST_BE_ABSOLUTE",
            "The document path must be absolute.",
            false,
        )
    }

    pub const fn path_not_found() -> Self {
        Self::new(
            "PATH_NOT_FOUND",
            "The document path does not exist or cannot be resolved.",
            false,
        )
    }

    pub const fn platform_unsupported() -> Self {
        Self::new(
            "PLATFORM_UNSUPPORTED",
            "This read-only build requires POSIX file-descriptor safety support.",
            false,
        )
    }

    pub const fn path_outside_allowed_root() -> Self {
        Self::new(
            "PATH_OUTSIDE_ALLOWED_ROOT",
            "The document is outside the configured allowed roots.",
            false,
        )
    }

    pub const fn not_regular_file() -> Self {
        Self::new(
            "NOT_REGULAR_FILE",
            "The resolved document path is not a regular file.",
            false,
        )
    }

    pub const fn unsupported_extension() -> Self {
        Self::new(
            "UNSUPPORTED_EXTENSION",
            "Only .clip document files are accepted.",
            false,
        )
    }

    pub const fn file_too_large() -> Self {
        Self::new(
            "FILE_TOO_LARGE",
            "The document exceeds the configured file-size limit.",
            false,
        )
    }

    pub const fn invalid_magic() -> Self {
        Self::new(
            "INVALID_CLIP_MAGIC",
            "The document does not have the expected CLIP container magic.",
            false,
        )
    }

    pub const fn cache_directory_required() -> Self {
        Self::new(
            "CACHE_DIRECTORY_REQUIRED",
            "A cache directory outside the document directory is required for thumbnails.",
            false,
        )
    }

    pub const fn invalid_cache_directory() -> Self {
        Self::new(
            "INVALID_CACHE_DIRECTORY",
            "The thumbnail cache directory is invalid or unavailable.",
            false,
        )
    }

    pub const fn adjacent_cache_directory() -> Self {
        Self::new(
            "CACHE_ADJACENT_TO_DOCUMENT",
            "The thumbnail cache directory must not be inside the document directory.",
            false,
        )
    }

    pub const fn parser_validation_failed() -> Self {
        Self::new(
            "PARSER_VALIDATION_FAILED",
            "The document could not be validated by the configured read-only parser.",
            false,
        )
    }

    pub const fn parser_timeout() -> Self {
        Self::new(
            "PARSER_TIMEOUT",
            "Document inspection exceeded the configured timeout.",
            true,
        )
    }

    pub const fn no_canvas() -> Self {
        Self::new(
            "NO_CANVAS_AVAILABLE",
            "The validated document does not contain an inspectable canvas.",
            false,
        )
    }

    pub const fn invalid_cursor() -> Self {
        Self::new(
            "INVALID_CURSOR",
            "The layer cursor is invalid for this document.",
            false,
        )
    }

    pub const fn layer_limit_exceeded() -> Self {
        Self::new(
            "LAYER_LIMIT_EXCEEDED",
            "The requested layer traversal exceeds the safe inspection limit.",
            false,
        )
    }

    pub const fn layer_depth_exceeded() -> Self {
        Self::new(
            "LAYER_DEPTH_EXCEEDED",
            "The requested layer traversal exceeds the safe nesting-depth limit.",
            false,
        )
    }

    pub const fn output_limit_exceeded() -> Self {
        Self::new(
            "OUTPUT_LIMIT_EXCEEDED",
            "The requested result exceeds the configured output limit.",
            false,
        )
    }

    pub const fn cache_write_failed() -> Self {
        Self::new(
            "CACHE_WRITE_FAILED",
            "The saved thumbnail could not be written to the configured cache.",
            false,
        )
    }

    pub const fn cache_integrity_failed() -> Self {
        Self::new(
            "CACHE_INTEGRITY_FAILED",
            "The existing cached thumbnail did not match its content address.",
            false,
        )
    }
}
