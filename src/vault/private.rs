//! Owner-only permissions for runtime state files and directories.
//!
//! The index database stores full note content and the audit database stores
//! paths and provenance, so neither may be readable by other local users. On
//! non-Unix platforms these are no-ops; ACLs are left to the operator.

use std::path::Path;

/// Ensure `path` exists as a file readable and writable only by its owner.
///
/// Call before opening a SQLite database so the file is never created with
/// the process umask. Existing files are tightened, not loosened further.
///
/// # Errors
/// Propagates filesystem errors from creation or permission changes.
pub(crate) fn private_file(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(path)?;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
    Ok(())
}

/// Restrict an existing directory to its owner.
///
/// # Errors
/// Propagates filesystem errors from the permission change.
pub(crate) fn private_dir(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))?;
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
    Ok(())
}
