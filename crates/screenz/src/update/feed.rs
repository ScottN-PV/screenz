use crate::Result;
use windows::{Data::Json::JsonObject, Win32::Security::Cryptography::*, core::HSTRING};

// Release verification public key (ECDSA P-256 uncompressed X || Y).
#[cfg(not(feature = "setup-test"))]
const PUBLIC_KEY: &str = "1A47B27AE32FBDD4643FF978E271E2E5C1FE824569D0774159CC1F95AD70D2A82EDE0B5647ADB5B685FBB3FF4ADE42CAA23F23F078C8CB7A6C2147A7BE5568F0";
// Separate test verification public key used only by setup-test builds.
#[cfg(feature = "setup-test")]
const PUBLIC_KEY: &str = "817F276CDEC65A9965E2B7C5F618B7B47CAAD1FECA9FCABA2947B85F4A5FB04496A3EC9BFD93938B22A28DD39D0206A45055D547D1FD4188A18DFACB3C51AB3B";
pub const MAX: usize = 32 * 1024 * 1024;
pub const META: usize = 8192;

pub fn hash(bytes: &[u8]) -> Result<[u8; 32]> {
    let mut digest = [0; 32];
    unsafe { BCryptHash(BCRYPT_SHA256_ALG_HANDLE, None, bytes, &mut digest).ok()? };
    Ok(digest)
}
fn decode<const N: usize>(s: &str) -> Result<[u8; N]> {
    if s.len() != 2 * N || !s.is_ascii() {
        return Err("invalid hex".into());
    }
    let mut out = [0; N];
    for (i, b) in out.iter_mut().enumerate() {
        *b = u8::from_str_radix(&s[i * 2..i * 2 + 2], 16)?;
    }
    Ok(out)
}
fn verify_with_key(bytes: &[u8], signature: &[u8], public_key: &[u8; 64]) -> Result<()> {
    let digest = hash(bytes)?;
    let mut blob = Vec::with_capacity(72);
    blob.extend(BCRYPT_ECDSA_PUBLIC_P256_MAGIC.to_le_bytes());
    blob.extend(32u32.to_le_bytes());
    blob.extend(public_key);
    let mut key = BCRYPT_KEY_HANDLE::default();
    unsafe {
        BCryptImportKeyPair(
            BCRYPT_ECDSA_P256_ALG_HANDLE,
            None,
            BCRYPT_ECCPUBLIC_BLOB,
            &mut key,
            &blob,
            0,
        )
        .ok()?;
        let result = BCryptVerifySignature(key, None, &digest, signature, BCRYPT_FLAGS(0));
        let _ = BCryptDestroyKey(key);
        result.ok()?;
    }
    Ok(())
}
fn verify(bytes: &[u8], signature: &[u8]) -> Result<()> {
    verify_with_key(bytes, signature, &decode::<64>(PUBLIC_KEY)?)
}
fn version(s: &str) -> Result<[u16; 3]> {
    let mut parts = s.split('.');
    let mut v = [0; 3];
    for n in &mut v {
        let part = parts.next().ok_or("missing component")?;
        *n = part.parse()?;
        if n.to_string() != part {
            return Err("invalid version".into());
        }
    }
    if parts.next().is_some() {
        return Err("invalid version".into());
    }
    Ok(v)
}
#[derive(Clone, Debug)]
pub struct Release {
    pub version: String,
    pub file: String,
    pub size: usize,
    pub notes: String,
    digest: [u8; 32],
}
impl Release {
    fn parse(bytes: &[u8]) -> Result<Self> {
        let json = JsonObject::Parse(&HSTRING::from(std::str::from_utf8(bytes)?))?;
        let field = |key: &str| {
            json.GetNamedString(&key.into())
                .map(|s| s.to_string_lossy())
        };
        let v = field("version")?;
        let file = field("file")?;
        let size = json.GetNamedNumber(&"size".into())?;
        let notes = field("notes")?;
        version(&v)?;
        if file != format!("Screenz-Setup-{v}.exe")
            || !size.is_finite()
            || size.fract() != 0.0
            || !(1.0..=MAX as f64).contains(&size)
            || notes.len() > 1024
            || notes.contains('\0')
        {
            return Err("invalid release".into());
        }
        Ok(Self {
            version: v,
            file,
            size: size as usize,
            notes,
            digest: decode(&field("sha256")?)?,
        })
    }
    pub fn read(packet: &[u8]) -> Result<Self> {
        if !(65..=META + 64).contains(&packet.len()) {
            return Err("invalid manifest length".into());
        }
        let (sig, bytes) = packet.split_at(64);
        verify(bytes, sig)?;
        Self::parse(bytes)
    }
    pub fn newer(&self) -> Result<bool> {
        self.newer_than(env!("CARGO_PKG_VERSION"))
    }
    fn newer_than(&self, current: &str) -> Result<bool> {
        Ok(version(&self.version)? > version(current)?)
    }
    pub fn check(&self, b: &[u8]) -> Result<()> {
        if b.len() != self.size || hash(b)? != self.digest {
            return Err("incorrect download length or digest".into());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::history::codec::Apartment;
    use windows::Win32::System::Com::COINIT_MULTITHREADED;

    fn sign_ephemeral(bytes: &[u8]) -> ([u8; 64], [u8; 64]) {
        let digest = hash(bytes).unwrap();
        let mut key = BCRYPT_KEY_HANDLE::default();
        let mut sig = [0u8; 64];
        let mut pub_blob = [0u8; 72];
        unsafe {
            BCryptGenerateKeyPair(BCRYPT_ECDSA_P256_ALG_HANDLE, &mut key, 256, 0)
                .ok()
                .unwrap();
            BCryptFinalizeKeyPair(key, 0).ok().unwrap();
            let mut n = 0;
            BCryptSignHash(key, None, &digest, Some(&mut sig), &mut n, BCRYPT_FLAGS(0))
                .ok()
                .unwrap();
            assert_eq!(n, 64);
            BCryptExportKey(
                key,
                None,
                BCRYPT_ECCPUBLIC_BLOB,
                Some(&mut pub_blob),
                &mut n,
                0,
            )
            .ok()
            .unwrap();
            assert_eq!(n, 72);
            let _ = BCryptDestroyKey(key);
        }
        let mut public_key = [0u8; 64];
        public_key.copy_from_slice(&pub_blob[8..72]);
        (public_key, sig)
    }

    #[test]
    fn versions_are_numeric_and_strict() {
        assert!(version("0.10.0").unwrap() > version("0.9.1").unwrap());
        for s in ["0.09.1", "-1", "1.2.3.4", "..", "1.0.0/", "65536.1.1"] {
            assert!(version(s).is_err());
        }
    }

    #[test]
    fn signature_verification_and_manifest_checks() -> Result<()> {
        crate::update::keep_mta_alive()?;
        let _com = Apartment::new(COINIT_MULTITHREADED)?;
        let payload = b"setup payload bytes";
        let digest = hash(payload)?;
        let hex: String = digest.iter().map(|b| format!("{b:02X}")).collect();
        let json = format!(
            r#"{{"version":"0.9.1","file":"Screenz-Setup-0.9.1.exe","size":{},"sha256":"{hex}","notes":"Faster start"}}"#,
            payload.len()
        );
        let (pub_key, mut sig) = sign_ephemeral(json.as_bytes());
        verify_with_key(json.as_bytes(), &sig, &pub_key)?;
        let mut tampered = json.as_bytes().to_vec();
        tampered[0] ^= 1;
        assert!(verify_with_key(&tampered, &sig, &pub_key).is_err());
        sig[0] ^= 1;
        assert!(verify_with_key(json.as_bytes(), &sig, &pub_key).is_err());

        // Real constant PUBLIC_KEY must reject an untrusted key signature.
        let mut packet = sig.to_vec();
        packet.extend_from_slice(json.as_bytes());
        assert!(Release::read(&packet).is_err());

        let r = Release::parse(json.as_bytes())?;
        assert!(r.newer_than("0.9.0")?);
        assert!(!r.newer_than("0.9.1")?);
        assert!(!r.newer_than("0.9.2")?);
        r.check(payload)?;
        assert!(r.check(&payload[..payload.len() - 1]).is_err());
        let mut bad = payload.to_vec();
        bad[0] ^= 0xff;
        assert!(r.check(&bad).is_err());

        // Reject bad filename, oversize, zero size, oversized notes.
        let bad_file = format!(
            r#"{{"version":"0.9.1","file":"../evil.exe","size":{},"sha256":"{hex}","notes":"ok"}}"#,
            payload.len()
        );
        assert!(Release::parse(bad_file.as_bytes()).is_err());
        let too_large = format!(
            r#"{{"version":"0.9.1","file":"Screenz-Setup-0.9.1.exe","size":{},"sha256":"{hex}","notes":"ok"}}"#,
            MAX + 1
        );
        assert!(Release::parse(too_large.as_bytes()).is_err());
        let zero = format!(
            r#"{{"version":"0.9.1","file":"Screenz-Setup-0.9.1.exe","size":0,"sha256":"{hex}","notes":"ok"}}"#
        );
        assert!(Release::parse(zero.as_bytes()).is_err());
        let long_notes = format!(
            r#"{{"version":"0.9.1","file":"Screenz-Setup-0.9.1.exe","size":{},"sha256":"{hex}","notes":"{}"}}"#,
            payload.len(),
            "a".repeat(1025)
        );
        assert!(Release::parse(long_notes.as_bytes()).is_err());
        // Repeated cross-thread COM apartment teardown must keep JsonObject factory valid.
        for _ in 0..5 {
            let raw = json.clone();
            std::thread::spawn(move || {
                crate::update::keep_mta_alive().unwrap();
                let _com = Apartment::new(COINIT_MULTITHREADED).unwrap();
                Release::parse(raw.as_bytes()).unwrap();
            })
            .join()
            .unwrap();
        }
        Ok(())
    }

    #[test]
    fn release_and_test_keys_are_mutually_rejected() -> Result<()> {
        // Public test vectors over a non-manifest string (no private keys in repo).
        const MSG: &[u8] = b"screenz-key-isolation-test";
        const RELEASE_KEY: &str = "1A47B27AE32FBDD4643FF978E271E2E5C1FE824569D0774159CC1F95AD70D2A82EDE0B5647ADB5B685FBB3FF4ADE42CAA23F23F078C8CB7A6C2147A7BE5568F0";
        const TEST_KEY: &str = "817F276CDEC65A9965E2B7C5F618B7B47CAAD1FECA9FCABA2947B85F4A5FB04496A3EC9BFD93938B22A28DD39D0206A45055D547D1FD4188A18DFACB3C51AB3B";
        const RELEASE_SIG: &str = "5DE07EB5A9D03785D2934E6ED4D0BDB5E3E5405265D176928CD69DAF3343914BC89EADC858E4386D2DB0EE92073656A5843F61B05CC134A6962D1A3567BB61B6";
        const TEST_SIG: &str = "50A611E283B7B97E62FEF6A1619CA33C799C67A75BA3F77249F4799F7D9FB64E544A1895FE0DB1B0B9691DB06CD69614E51C2F0AF649336FF8E55C01D0251319";

        assert_ne!(RELEASE_KEY, TEST_KEY);
        let release_sig = decode::<64>(RELEASE_SIG)?;
        let test_sig = decode::<64>(TEST_SIG)?;

        // Cross-check both public keys directly.
        verify_with_key(MSG, &release_sig, &decode::<64>(RELEASE_KEY)?)?;
        assert!(verify_with_key(MSG, &test_sig, &decode::<64>(RELEASE_KEY)?).is_err());
        verify_with_key(MSG, &test_sig, &decode::<64>(TEST_KEY)?)?;
        assert!(verify_with_key(MSG, &release_sig, &decode::<64>(TEST_KEY)?).is_err());

        // Active build must accept only its own key and refuse the other.
        #[cfg(not(feature = "setup-test"))]
        {
            assert_eq!(PUBLIC_KEY, RELEASE_KEY);
            verify(MSG, &release_sig)?;
            assert!(verify(MSG, &test_sig).is_err());
        }
        #[cfg(feature = "setup-test")]
        {
            assert_eq!(PUBLIC_KEY, TEST_KEY);
            verify(MSG, &test_sig)?;
            assert!(verify(MSG, &release_sig).is_err());
        }
        Ok(())
    }
}
