use std::collections::HashSet;

use benito_server::auth::{hash_password, invite_code, new_session_token, verify_password};

#[test]
fn password_hash_round_trip_and_rejects_bad_input() {
    let password = "correct horse battery staple";
    let hash = hash_password(password).unwrap();
    assert!(verify_password(password, &hash).unwrap());
    assert!(!verify_password("wrong password", &hash).unwrap());
    assert!(!verify_password("", &hash).unwrap());
    assert_ne!(hash, hash_password(password).unwrap());
    assert!(!verify_password(password, "not a password hash").unwrap());
}

#[test]
fn session_tokens_are_unique_and_url_safe() {
    let mut tokens = HashSet::new();
    for _ in 0..200 {
        let token = new_session_token();
        assert_eq!(token.len(), 64);
        assert!(token.bytes().all(|b| b"0123456789abcdef".contains(&b)));
        assert!(tokens.insert(token));
    }
}

#[test]
fn invite_codes_use_fixed_alphabet_and_length() {
    let mut codes = HashSet::new();
    for _ in 0..200 {
        let code = invite_code();
        assert_eq!(code.len(), 8);
        assert!(code
            .bytes()
            .all(|b| b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789".contains(&b)));
        assert!(codes.insert(code));
    }
}
