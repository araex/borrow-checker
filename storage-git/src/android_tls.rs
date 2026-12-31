//! Install Android's current system CA certificates directly into libgit2.
//!
//! OpenSSL's desktop defaults are absent on Android, its directory lookup is
//! incompatible with Android's legacy subject hashes, and file-mode loading
//! can fail in `no-stdio` builds. Rust therefore reads the public system
//! certificates, OpenSSL parses them from memory, and each one is added to
//! libgit2's trust store directly. No roots or CA bundle are shipped.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

#[cfg(target_os = "android")]
use borrowchecker_storage::StorageError;
#[cfg(target_os = "android")]
use foreign_types_shared::ForeignType;
use openssl::x509::X509;

/// Android CA directories, preferring Conscrypt's APEX store on Android 14+.
const DIRECTORIES: [&str; 2] = [
    "/apex/com.android.conscrypt/cacerts",
    "/system/etc/security/cacerts",
];

/// Install every readable system certificate and return the number added.
/// Returns an error when no certificate could be installed.
#[cfg(target_os = "android")]
pub fn install_system() -> Result<u32, StorageError> {
    let count = install(&DIRECTORIES.map(PathBuf::from));
    if count == 0 {
        return Err(StorageError::InvalidData(
            "no system CA certificates could be added to libgit2's trust store".to_string(),
        ));
    }
    Ok(count)
}

/// Install certificates from `dirs`, skipping missing directories and bad
/// files. Identical certificates present in both Android stores are added once.
#[cfg(target_os = "android")]
fn install(dirs: &[PathBuf]) -> u32 {
    install_with(dirs, add)
}

/// Testable installation loop. The callback is the only operation that mutates
/// libgit2's process-wide trust store; host tests substitute a recording mock.
fn install_with(dirs: &[PathBuf], mut add_cert: impl FnMut(&X509) -> bool) -> u32 {
    let mut seen = HashSet::new();
    let mut count = 0;

    for dir in dirs {
        let Ok(entries) = fs::read_dir(dir) else {
            continue;
        };
        let mut files: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
        files.sort();
        for file in files {
            for cert in certs_in(&file) {
                let Ok(der) = cert.to_der() else {
                    continue;
                };
                if !seen.insert(der) {
                    continue;
                }
                if add_cert(&cert) {
                    count += 1;
                }
            }
        }
    }
    count
}

/// Certificates in one file. Android appends a text dump after the PEM block,
/// which OpenSSL's PEM reader skips. Unreadable or malformed files yield none.
fn certs_in(file: &Path) -> Vec<X509> {
    fs::read(file)
        .ok()
        .and_then(|bytes| X509::stack_from_pem(&bytes).ok())
        .unwrap_or_default()
}

/// Add one parsed certificate to libgit2's OpenSSL trust store.
#[cfg(target_os = "android")]
fn add(cert: &X509) -> bool {
    libgit2_sys::init();
    // SAFETY: libgit2 is initialized and `X509_STORE_add_cert` takes its own
    // reference to the certificate, so our Rust-owned reference can be freed
    // after this call. The option and pointer types match this exact
    // libgit2-sys/openssl-sys dependency version.
    let rc = unsafe {
        libgit2_sys::git_libgit2_opts(
            libgit2_sys::GIT_OPT_ADD_SSL_X509_CERT as std::os::raw::c_int,
            cert.as_ptr(),
        )
    };
    rc == 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    use openssl::asn1::Asn1Time;
    use openssl::bn::BigNum;
    use openssl::ec::{EcGroup, EcKey};
    use openssl::hash::MessageDigest;
    use openssl::nid::Nid;
    use openssl::pkey::PKey;
    use openssl::x509::X509Name;

    fn temp_dir(name: &str) -> PathBuf {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "borrowchecker-android-tls-{name}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&path).unwrap();
        path
    }

    fn certificate(common_name: &str) -> X509 {
        let group = EcGroup::from_curve_name(Nid::X9_62_PRIME256V1).unwrap();
        let key = PKey::from_ec_key(EcKey::generate(&group).unwrap()).unwrap();
        let mut name = X509Name::builder().unwrap();
        name.append_entry_by_text("CN", common_name).unwrap();
        let name = name.build();

        let mut cert = X509::builder().unwrap();
        cert.set_version(2).unwrap();
        let serial = BigNum::from_u32(1).unwrap().to_asn1_integer().unwrap();
        cert.set_serial_number(&serial).unwrap();
        cert.set_subject_name(&name).unwrap();
        cert.set_issuer_name(&name).unwrap();
        cert.set_pubkey(&key).unwrap();
        cert.set_not_before(&Asn1Time::days_from_now(0).unwrap())
            .unwrap();
        cert.set_not_after(&Asn1Time::days_from_now(1).unwrap())
            .unwrap();
        cert.sign(&key, MessageDigest::sha256()).unwrap();
        cert.build()
    }

    #[test]
    fn apex_directory_is_preferred() {
        assert_eq!(DIRECTORIES[0], "/apex/com.android.conscrypt/cacerts");
        assert_eq!(DIRECTORIES[1], "/system/etc/security/cacerts");
    }

    #[test]
    fn install_reads_valid_certificates_and_deduplicates() {
        let dir = temp_dir("install");
        let missing = dir.join("missing");
        let certs = dir.join("cacerts");
        fs::create_dir_all(&certs).unwrap();
        let cert = certificate("BorrowChecker test root");
        let mut pem = cert.to_pem().unwrap();
        pem.extend_from_slice(b"Certificate:\n    Data: text dump\n");
        fs::write(certs.join("a.0"), &pem).unwrap();
        fs::write(certs.join("duplicate.0"), &pem).unwrap();
        fs::write(certs.join("broken.0"), b"not a certificate").unwrap();

        let mut added = Vec::new();
        let count = install_with(&[missing, certs], |cert| {
            added.push(cert.to_der().unwrap());
            true
        });

        assert_eq!(count, 1);
        assert_eq!(added, [cert.to_der().unwrap()]);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn failed_install_is_not_counted() {
        let dir = temp_dir("failed-install");
        fs::write(dir.join("a.0"), certificate("Test root").to_pem().unwrap()).unwrap();
        assert_eq!(install_with(std::slice::from_ref(&dir), |_| false), 0);
        fs::remove_dir_all(dir).unwrap();
    }
}
