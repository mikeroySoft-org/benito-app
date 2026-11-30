use std::collections::HashSet;

use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use base64::Engine;
use benito_server::device_auth::{
    auth_message, canonical_public_key, digests_match, hash_secret, is_synthetic_email,
    new_invite_secret, parse_public_key, synthetic_email, verify,
};
use p256::ecdsa::signature::Signer;
use p256::ecdsa::{Signature, SigningKey};
use rand::rngs::OsRng;

#[test]
fn public_key_parsing_and_canonical_form() {
    let signing_key = SigningKey::random(&mut OsRng);
    let key = signing_key.verifying_key();
    let canonical = canonical_public_key(key);
    assert_eq!(
        canonical,
        STANDARD.encode(key.to_encoded_point(false).as_bytes())
    );
    for compressed in [false, true] {
        let point = key.to_encoded_point(compressed);
        for encoding in [
            STANDARD.encode(point.as_bytes()),
            URL_SAFE_NO_PAD.encode(point.as_bytes()),
        ] {
            let parsed = parse_public_key(&encoding).unwrap();
            assert_eq!(canonical_public_key(&parsed), canonical);
        }
    }
    let parsed = parse_public_key(&canonical).unwrap();
    assert_eq!(canonical_public_key(&parsed), canonical);
    for invalid in [STANDARD.encode([0u8; 32]), "not base64!".into(), "".into()] {
        assert!(parse_public_key(&invalid).is_none());
    }
}

#[test]
fn signature_verification_rejects_tampering() {
    let signing_key = SigningKey::random(&mut OsRng);
    let wrong_key = SigningKey::random(&mut OsRng);
    let message = auth_message("test-device", 1_700_000_000);
    assert_eq!(message, "benito-device-auth:v1:test-device:1700000000");
    let signature: Signature = signing_key.sign(message.as_bytes());
    let der = signature.to_der();
    let raw = signature.to_bytes();
    for bytes in [der.as_bytes(), &raw[..]] {
        let encoded = STANDARD.encode(bytes);
        assert!(verify(
            signing_key.verifying_key(),
            message.as_bytes(),
            &encoded
        ));
        assert!(!verify(
            wrong_key.verifying_key(),
            message.as_bytes(),
            &encoded
        ));
        assert!(!verify(
            signing_key.verifying_key(),
            auth_message("test-device", 1_700_000_001).as_bytes(),
            &encoded
        ));
        assert!(!verify(
            signing_key.verifying_key(),
            message.as_bytes(),
            &STANDARD.encode(&bytes[..bytes.len() / 2])
        ));
    }
}

#[test]
fn secret_hashing_and_digest_compare() {
    let digest = hash_secret("invite secret");
    let other = hash_secret("different secret");
    assert_eq!(digest, hash_secret("invite secret"));
    assert_eq!(digest, hash_secret("  invite secret\n"));
    assert_ne!(digest, other);
    assert!(digests_match(&digest, &digest));
    assert!(!digests_match(&digest, &other));
    assert!(!digests_match(&digest, &digest[..digest.len() - 1]));

    let mut secrets = HashSet::new();
    for _ in 0..200 {
        assert!(secrets.insert(new_invite_secret()));
    }
}

#[test]
fn synthetic_email_round_trip() {
    let email = synthetic_email("test-user");
    assert_eq!(email, "test-user@device.benito.invalid");
    assert!(is_synthetic_email(&email));
    assert!(!is_synthetic_email("ada@example.com"));
}
