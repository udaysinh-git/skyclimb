//! The enrolled owner: a few speaker embeddings plus the model they came from. Never audio.
//!
//! Stored as JSON at `%LOCALAPPDATA%\skyclimb\voice\voiceid\profile.json`. The folder and the
//! file get a protected ACL that grants the current user alone full control (inherited ACEs
//! from `%LOCALAPPDATA%`, such as SYSTEM and Administrators, are removed). An administrator can
//! still take ownership; the point is that other standard accounts cannot read or swap it.
//! Embeddings are biometric data: they cannot be turned back into audio, but they identify the
//! voice to anyone holding the same model.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::model::ModelSpec;

pub const FORMAT: u32 = 1;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Profile {
    pub format: u32,
    pub model_id: String,
    pub model_version: u32,
    pub model_sha256: String,
    pub dim: usize,
    /// One L2-normalised embedding per enrolment sample.
    pub embeddings: Vec<Vec<f32>>,
    /// Speech in each enrolment sample, ms.
    pub speech_ms: Vec<u32>,
    pub created_unix: u64,
}

/// `%LOCALAPPDATA%\skyclimb\voice\voiceid`.
pub fn dir() -> PathBuf {
    crate::model::data_dir().join("voiceid")
}

/// `%LOCALAPPDATA%\skyclimb\voice\voiceid\profile.json`.
pub fn default_path() -> PathBuf {
    dir().join("profile.json")
}

/// How the file ended up protected.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Acl {
    /// Protected ACL, current user only.
    UserOnly,
    /// Setting the ACL failed; the file has the folder's inherited permissions. Reported, not
    /// fatal: `%LOCALAPPDATA%` is already private to the user on a default Windows install.
    Inherited,
}

impl Profile {
    pub fn new(model: &ModelSpec, embeddings: Vec<Vec<f32>>, speech_ms: Vec<u32>) -> Self {
        let dim = embeddings.first().map_or(0, Vec::len);
        Self {
            format: FORMAT,
            model_id: model.id.to_string(),
            model_version: model.version,
            model_sha256: model.sha256.to_string(),
            dim,
            embeddings,
            speech_ms,
            created_unix: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs()),
        }
    }

    /// The normalised mean of the embeddings: what a segment is scored against.
    pub fn centroid(&self) -> Vec<f32> {
        let mut c = vec![0f32; self.dim];
        for e in &self.embeddings {
            for (a, b) in c.iter_mut().zip(e) {
                *a += b;
            }
        }
        crate::normalise(&mut c);
        c
    }

    /// Checks the profile belongs to `model` and is well formed.
    pub fn check(&self, model: &ModelSpec) -> Result<(), String> {
        if self.format != FORMAT {
            return Err(format!("profile format {} is not {FORMAT}", self.format));
        }
        if self.model_id != model.id || self.model_version != model.version || self.model_sha256 != model.sha256 {
            return Err(format!(
                "profile was made with model {} v{}, not {} v{}; enrol again",
                self.model_id, self.model_version, model.id, model.version
            ));
        }
        if self.embeddings.is_empty() || self.dim == 0 || self.embeddings.iter().any(|e| e.len() != self.dim) {
            return Err("profile has no usable embeddings".into());
        }
        if self.embeddings.iter().flatten().any(|v| !v.is_finite()) {
            return Err("profile has non-finite values".into());
        }
        Ok(())
    }

    pub fn load(path: &Path) -> Result<Self, String> {
        let s = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
        serde_json::from_str(&s).map_err(|e| format!("{}: {e}", path.display()))
    }

    /// Writes the profile atomically, making the folder and file user-only where possible.
    pub fn save(&self, path: &Path) -> Result<Acl, String> {
        let parent = path.parent().ok_or("profile path has no folder")?;
        std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
        let dir_ok = user_only(parent, true).is_ok();
        let json = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        let part = path.with_extension("json.part");
        std::fs::write(&part, json).map_err(|e| format!("{}: {e}", part.display()))?;
        let file_ok = user_only(&part, false).is_ok();
        std::fs::rename(&part, path).map_err(|e| format!("{}: {e}", path.display()))?;
        Ok(if dir_ok && file_ok { Acl::UserOnly } else { Acl::Inherited })
    }

    /// Deletes the stored profile ("forget my voice"). Missing is not an error.
    pub fn delete(path: &Path) -> Result<(), String> {
        match std::fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(format!("{}: {e}", path.display())),
        }
    }
}

/// Replaces the DACL of `path` with one entry: the current user, full control, inherited by
/// children when `dir`. Inherited entries are blocked.
#[cfg(windows)]
pub fn user_only(path: &Path, dir: bool) -> Result<(), String> {
    use windows::Win32::Foundation::{ERROR_SUCCESS, HLOCAL, LocalFree};
    use windows::Win32::Security::Authorization::{
        EXPLICIT_ACCESS_W, NO_MULTIPLE_TRUSTEE, SE_FILE_OBJECT, SET_ACCESS, SetEntriesInAclW, SetNamedSecurityInfoW, TRUSTEE_IS_NAME,
        TRUSTEE_IS_USER, TRUSTEE_W,
    };
    use windows::Win32::Security::{
        ACL, DACL_SECURITY_INFORMATION, NO_INHERITANCE, PROTECTED_DACL_SECURITY_INFORMATION, SUB_CONTAINERS_AND_OBJECTS_INHERIT,
    };
    use windows::core::{PCWSTR, PWSTR};

    const FILE_ALL_ACCESS: u32 = 0x001F_01FF;
    let mut who: Vec<u16> = "CURRENT_USER\0".encode_utf16().collect();
    let ea = EXPLICIT_ACCESS_W {
        grfAccessPermissions: FILE_ALL_ACCESS,
        grfAccessMode: SET_ACCESS,
        grfInheritance: if dir { SUB_CONTAINERS_AND_OBJECTS_INHERIT } else { NO_INHERITANCE },
        Trustee: TRUSTEE_W {
            pMultipleTrustee: std::ptr::null_mut(),
            MultipleTrusteeOperation: NO_MULTIPLE_TRUSTEE,
            TrusteeForm: TRUSTEE_IS_NAME,
            TrusteeType: TRUSTEE_IS_USER,
            ptstrName: PWSTR(who.as_mut_ptr()),
        },
    };
    let mut acl: *mut ACL = std::ptr::null_mut();
    // SAFETY: `ea` and the name it points to outlive the call; `acl` is an out-parameter freed
    // with LocalFree below.
    let r = unsafe { SetEntriesInAclW(Some(&[ea]), None, &mut acl) };
    if r != ERROR_SUCCESS {
        return Err(format!("SetEntriesInAcl failed: {}", r.0));
    }
    let wide: Vec<u16> = path.as_os_str().to_string_lossy().encode_utf16().chain([0]).collect();
    // SAFETY: `wide` is NUL-terminated; `acl` came from SetEntriesInAclW.
    let r = unsafe {
        SetNamedSecurityInfoW(
            PCWSTR(wide.as_ptr()),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            None,
            None,
            Some(acl),
            None,
        )
    };
    // SAFETY: allocated by SetEntriesInAclW with LocalAlloc.
    unsafe {
        LocalFree(Some(HLOCAL(acl.cast())));
    }
    if r != ERROR_SUCCESS {
        return Err(format!("SetNamedSecurityInfo failed: {}", r.0));
    }
    Ok(())
}

#[cfg(not(windows))]
pub fn user_only(_path: &Path, _dir: bool) -> Result<(), String> {
    Err("not supported".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Profile {
        let mut a = vec![1.0f32, 0.0, 0.0];
        let mut b = vec![0.8f32, 0.6, 0.0];
        crate::normalise(&mut a);
        crate::normalise(&mut b);
        Profile::new(crate::model::DEFAULT, vec![a, b], vec![3000, 2800])
    }

    #[test]
    fn saves_user_only_and_round_trips() {
        let dir = std::env::temp_dir().join(format!("skyclimb-voiceid-profile-test-{}", std::process::id()));
        let path = dir.join("profile.json");
        let p = sample();
        let acl = p.save(&path).unwrap();
        assert_eq!(acl, Acl::UserOnly);
        let q = Profile::load(&path).unwrap();
        assert_eq!(p, q);
        q.check(crate::model::DEFAULT).unwrap();
        let c = q.centroid();
        assert!((c.iter().map(|v| v * v).sum::<f32>() - 1.0).abs() < 1e-5);
        Profile::delete(&path).unwrap();
        Profile::delete(&path).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn refuses_another_model() {
        let mut p = sample();
        p.model_id = "other".into();
        assert!(p.check(crate::model::DEFAULT).is_err());
        let mut p = sample();
        p.embeddings[1].push(0.0);
        assert!(p.check(crate::model::DEFAULT).is_err());
    }
}
