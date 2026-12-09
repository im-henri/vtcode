//! The signed description of a release, published as `vtcode-update.json`.
//! `examples/update_key.rs` signs with this same module, so signing and
//! checking cannot disagree about the format.
//!
//! One file holds the description and its signatures. With separate files, a
//! release published between two downloads would look like tampering.
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub(crate) const FILE_NAME: &str = "vtcode-update.json";
pub(crate) const MAX_BYTES: u64 = 1024 * 1024;
pub(crate) const MODEL_FILE: &str = "vtcomplete_inline_model.bin";
pub(crate) const MAX_MODEL_BYTES: u64 = 256 * 1024 * 1024;
const FORMAT: u32 = 1;
/// Keeps these signatures from being valid for any other kind of data.
const CONTEXT: &[u8] = b"VTCode update manifest v1\n";
const MAX_ARCHIVE_BYTES: u64 = 512 * 1024 * 1024;
const MAX_BINARY_BYTES: u64 = 1024 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Release {
    pub format_version: u32,
    pub product: String,
    pub version: String,
    /// Remote connections need the same protocol at both ends.
    pub remote_protocol: u32,
    /// Markdown.
    #[serde(default)]
    pub notes: String,
    /// Keyed by the platform identifier in the archive name.
    pub packages: BTreeMap<String, Package>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vtcomplete_model: Option<ModelAsset>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Package {
    pub archive: String,
    pub size: u64,
    pub sha256: String,
    pub binary_size: u64,
    pub binary_sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ModelAsset {
    pub size: u64,
    pub sha256: String,
}

#[derive(Serialize, Deserialize)]
struct Envelope {
    /// Base64, so the signed bytes survive any reformatting of this file.
    payload: String,
    signatures: Vec<String>,
}

pub(crate) fn archive_name(version: &str, target: &str) -> String {
    let extension = if target.contains("windows") {
        "zip"
    } else {
        "tar.gz"
    };
    format!("vtcode-{version}-{target}-portable.{extension}")
}

impl Release {
    pub(crate) fn semantic_version(&self) -> Option<semver::Version> {
        semver::Version::parse(&self.version).ok()
    }

    /// Signed data can still be wrong. File names and sizes decide what is
    /// downloaded and written, so check them as if they were untrusted.
    fn validate(&self) -> Result<(), String> {
        if self.format_version != FORMAT {
            return Err(
                "This update needs a newer updater. Download it from the releases page.".into(),
            );
        }
        let version = self
            .semantic_version()
            .ok_or("The update has an invalid version")?;
        if self.product != "VTCode" || !version.pre.is_empty() || !version.build.is_empty() {
            return Err("The update information describes something else".into());
        }
        let hash = |value: &str| {
            value.len() == 64
                && value
                    .bytes()
                    .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
        };
        for (target, package) in &self.packages {
            if package.archive != archive_name(&self.version, target)
                || !target
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"-_.".contains(&byte))
                || !(1..=MAX_ARCHIVE_BYTES).contains(&package.size)
                || !(1..=MAX_BINARY_BYTES).contains(&package.binary_size)
                || !hash(&package.sha256)
                || !hash(&package.binary_sha256)
            {
                return Err(format!("The update package for {target} is invalid"));
            }
        }
        if self.vtcomplete_model.as_ref().is_some_and(|model| {
            !(1..=MAX_MODEL_BYTES).contains(&model.size) || !hash(&model.sha256)
        }) {
            return Err("The VTComplete model release information is invalid".into());
        }
        Ok(())
    }
}

/// Public keys, one base64 value per line. `#` starts a comment.
pub(crate) fn parse_keys(text: &str) -> Vec<Vec<u8>> {
    text.lines()
        .map(|line| line.split('#').next().unwrap_or_default().trim())
        .filter(|line| !line.is_empty())
        .filter_map(|line| STANDARD.decode(line).ok())
        .filter(|key| key.len() == 32)
        .collect()
}

/// Nothing in the payload is looked at before a signature by a known key
/// has been verified.
pub(crate) fn verify(bytes: &[u8], keys: &[Vec<u8>]) -> Result<Release, String> {
    use ring::signature::{ED25519, UnparsedPublicKey};
    const INVALID: &str = "The update information is damaged";
    if bytes.len() as u64 > MAX_BYTES {
        return Err(INVALID.into());
    }
    let envelope: Envelope = serde_json::from_slice(bytes).map_err(|_| INVALID)?;
    let payload = STANDARD.decode(&envelope.payload).map_err(|_| INVALID)?;
    let message = [CONTEXT, &payload].concat();
    let trusted = envelope
        .signatures
        .iter()
        .take(8)
        .filter_map(|signature| STANDARD.decode(signature).ok())
        .any(|signature| {
            keys.iter().any(|key| {
                UnparsedPublicKey::new(&ED25519, key)
                    .verify(&message, &signature)
                    .is_ok()
            })
        });
    if !trusted {
        return Err("The update is not signed by VTCode's release key, so it was rejected".into());
    }
    // Read the format first: newer formats can change every other field.
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Format {
        format_version: u32,
    }
    let format: Format = serde_json::from_slice(&payload).map_err(|_| INVALID)?;
    if format.format_version != FORMAT {
        return Err(
            "This update needs a newer updater. Download it from the releases page.".into(),
        );
    }
    let release: Release = serde_json::from_slice(&payload).map_err(|_| INVALID)?;
    release.validate()?;
    Ok(release)
}

/// `private_keys` are PKCS#8 documents.
#[allow(dead_code)] // Used by examples/update_key.rs and tests.
pub(crate) fn sign(payload: &[u8], private_keys: &[Vec<u8>]) -> Result<Vec<u8>, String> {
    use ring::signature::Ed25519KeyPair;
    let release: Release =
        serde_json::from_slice(payload).map_err(|error| format!("Invalid payload: {error}"))?;
    release.validate()?;
    if private_keys.is_empty() {
        return Err("A signing key is required".into());
    }
    let message = [CONTEXT, payload].concat();
    let signatures = private_keys
        .iter()
        .map(|key| {
            Ed25519KeyPair::from_pkcs8(key)
                .map(|pair| STANDARD.encode(pair.sign(&message)))
                .map_err(|_| "This is not a VTCode signing key".to_owned())
        })
        .collect::<Result<_, _>>()?;
    let mut bytes = serde_json::to_vec_pretty(&Envelope {
        payload: STANDARD.encode(payload),
        signatures,
    })
    .map_err(|error| error.to_string())?;
    bytes.push(b'\n');
    if bytes.len() as u64 > MAX_BYTES {
        return Err("The release notes are too long".into());
    }
    Ok(bytes)
}

/// Returns the PKCS#8 private key and the base64 public key.
#[allow(dead_code)] // Used by examples/update_key.rs and tests.
pub(crate) fn generate_key() -> Result<(Vec<u8>, String), String> {
    use ring::signature::{Ed25519KeyPair, KeyPair};
    let private = Ed25519KeyPair::generate_pkcs8(&ring::rand::SystemRandom::new())
        .map_err(|_| "Could not generate a key")?;
    let pair = Ed25519KeyPair::from_pkcs8(private.as_ref())
        .map_err(|_| "Could not read the generated key")?;
    let public = STANDARD.encode(pair.public_key().as_ref());
    Ok((private.as_ref().to_vec(), public))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn release(version: &str, target: &str) -> Release {
        Release {
            format_version: FORMAT,
            product: "VTCode".into(),
            version: version.into(),
            remote_protocol: 33,
            notes: "Notes".into(),
            vtcomplete_model: None,
            packages: [(
                target.to_owned(),
                Package {
                    archive: archive_name(version, target),
                    size: 10,
                    sha256: "a".repeat(64),
                    binary_size: 20,
                    binary_sha256: "b".repeat(64),
                },
            )]
            .into(),
        }
    }

    const TARGET: &str = "x86_64-pc-windows-msvc";

    #[test]
    fn only_an_embedded_key_can_sign_and_every_byte_is_covered() {
        let (private, public) = generate_key().unwrap();
        let (other_private, other_public) = generate_key().unwrap();
        let keys = parse_keys(&format!("# release keys\n{public} # main\n\nnot-a-key\n"));
        assert_eq!(keys.len(), 1);
        let expected = release("1.2.3", TARGET);
        let payload = serde_json::to_vec(&expected).unwrap();
        let signed = sign(&payload, std::slice::from_ref(&private)).unwrap();
        assert_eq!(verify(&signed, &keys).unwrap(), expected);

        // Either key is enough, which allows replacing a lost one.
        let backup_only = sign(&payload, std::slice::from_ref(&other_private)).unwrap();
        assert!(verify(&backup_only, &keys).is_err());
        let both_keys = parse_keys(&format!("{public}\n{other_public}"));
        verify(&backup_only, &both_keys).unwrap();
        verify(&sign(&payload, &[other_private, private]).unwrap(), &keys).unwrap();

        assert!(verify(&signed, &[]).is_err());
        let mut envelope: serde_json::Value = serde_json::from_slice(&signed).unwrap();
        for index in [0, payload.len() / 2, payload.len() - 1] {
            let mut changed = payload.clone();
            changed[index] ^= 1;
            envelope["payload"] = STANDARD.encode(changed).into();
            let error = verify(&serde_json::to_vec(&envelope).unwrap(), &keys).unwrap_err();
            assert!(error.contains("not signed"), "{error}");
        }
        for damaged in [&b""[..], b"{}", b"[]", &signed[..signed.len() / 2]] {
            assert!(verify(damaged, &keys).is_err());
        }
    }

    #[test]
    fn signed_names_versions_sizes_and_hashes_are_still_checked() {
        let (private, _) = generate_key().unwrap();
        let check = |edit: &dyn Fn(&mut Release)| {
            let mut release = release("1.2.3", TARGET);
            edit(&mut release);
            sign(
                &serde_json::to_vec(&release).unwrap(),
                std::slice::from_ref(&private),
            )
        };
        check(&|_| {}).unwrap();
        let package = |release: &mut Release, edit: &dyn Fn(&mut Package)| {
            edit(release.packages.get_mut(TARGET).unwrap());
        };
        let invalid: [&dyn Fn(&mut Release); 9] = [
            &|release| release.version = "../1.2.3".into(),
            &|release| release.version = "1.2.3-rc.1".into(),
            &|release| release.product = "Other".into(),
            &|release| release.format_version = 2,
            &|release| package(release, &|package| package.archive = "../x.zip".into()),
            &|release| package(release, &|package| package.size = 0),
            &|release| package(release, &|package| package.binary_size = u64::MAX),
            &|release| package(release, &|package| package.sha256 = "A".repeat(64)),
            &|release| package(release, &|package| package.binary_sha256 = "".into()),
        ];
        for (index, edit) in invalid.iter().enumerate() {
            assert!(check(edit).is_err(), "case {index}");
        }
    }
}
