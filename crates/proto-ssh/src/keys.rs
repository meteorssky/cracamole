use russh::keys::{Algorithm, HashAlg, PrivateKey};

#[derive(Debug, PartialEq, Eq)]
pub enum KeyError {
    /// The key is encrypted and no (or the wrong) passphrase was supplied.
    NeedsPassphrase,
    Invalid(String),
}

/// Parse a private key (OpenSSH, PEM or PuTTY format). Mirrors the C two-step import: first without
/// a passphrase, then — only if that failed — with one.
pub fn load_private_key(text: &str, passphrase: Option<&str>) -> Result<PrivateKey, KeyError> {
    match russh::keys::decode_secret_key(text, passphrase) {
        Ok(k) => Ok(k),
        Err(russh::keys::Error::KeyIsEncrypted) => Err(KeyError::NeedsPassphrase),
        Err(e) => {
            // A wrong passphrase on an encrypted key surfaces as a decryption/format error.
            if passphrase.is_some() || looks_encrypted(text) {
                if passphrase.is_some() {
                    Err(KeyError::Invalid(format!("unable to decrypt key: {e}")))
                } else {
                    Err(KeyError::NeedsPassphrase)
                }
            } else {
                Err(KeyError::Invalid(e.to_string()))
            }
        }
    }
}

/// Public, secret-free facts about a private key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyInfo {
    /// SSH algorithm name, e.g. `ssh-ed25519`.
    pub algorithm: String,
    /// OpenSSH SHA-256 fingerprint: `SHA256:<unpadded base64>`.
    pub fingerprint: String,
}

/// Why [`inspect_private_key`] rejected its input. Deliberately carries no
/// text from the input or the underlying parser.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InspectError {
    /// Not a readable private key.
    InvalidFormat,
    /// Encrypted and no passphrase was supplied.
    NeedsPassphrase,
    /// The passphrase does not open the key (or the key is not encrypted and
    /// its format rejects a passphrase).
    WrongPassphrase,
    /// Readable, but this client cannot authenticate with it.
    UnsupportedAlgorithm,
}

impl std::fmt::Display for InspectError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::InvalidFormat => "invalid private key",
            Self::NeedsPassphrase => "private key requires a passphrase",
            Self::WrongPassphrase => "private key passphrase is incorrect",
            Self::UnsupportedAlgorithm => "unsupported private key algorithm",
        })
    }
}

impl std::error::Error for InspectError {}

/// Check that a private key can be used for authentication and describe it.
/// An empty passphrase means none. Success means [`load_private_key`] accepts
/// the same pair of arguments.
pub fn inspect_private_key(text: &str, passphrase: Option<&str>) -> Result<KeyInfo, InspectError> {
    let passphrase = passphrase.filter(|p| !p.is_empty());
    let key = match load_private_key(text, passphrase) {
        Ok(key) => key,
        Err(KeyError::NeedsPassphrase) => return Err(InspectError::NeedsPassphrase),
        Err(KeyError::Invalid(_)) => {
            // With a passphrase, tell a bad passphrase from a bad key.
            let readable = passphrase.is_some()
                && matches!(
                    load_private_key(text, None),
                    Ok(_) | Err(KeyError::NeedsPassphrase)
                );
            return Err(if readable {
                InspectError::WrongPassphrase
            } else {
                InspectError::InvalidFormat
            });
        }
    };
    let algorithm = key.algorithm();
    if !supported(&algorithm) {
        return Err(InspectError::UnsupportedAlgorithm);
    }
    Ok(KeyInfo {
        algorithm: algorithm.as_str().to_owned(),
        fingerprint: key.public_key().fingerprint(HashAlg::Sha256).to_string(),
    })
}

/// DSA and FIDO security keys parse but cannot sign here.
fn supported(algorithm: &Algorithm) -> bool {
    matches!(
        algorithm,
        Algorithm::Ed25519 | Algorithm::Rsa { .. } | Algorithm::Ecdsa { .. }
    )
}

fn looks_encrypted(text: &str) -> bool {
    text.contains("ENCRYPTED")
        || text.contains("Proc-Type: 4,ENCRYPTED")
        || text.contains("Encryption: aes")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn security_and_dsa_keys_are_unsupported() {
        for algorithm in [
            Algorithm::Dsa,
            Algorithm::SkEd25519,
            Algorithm::SkEcdsaSha2NistP256,
        ] {
            assert!(!supported(&algorithm), "{algorithm:?}");
        }
        assert!(supported(&Algorithm::Ed25519));
        assert!(supported(&Algorithm::Rsa { hash: None }));
    }
}
