use super::*;

fn hex(text: &str) -> Vec<u8> {
    (0..text.len() / 2)
        .map(|i| u8::from_str_radix(&text[2 * i..2 * i + 2], 16).unwrap())
        .collect()
}

fn keys(byte: u8) -> Keys {
    Keys::new(Zeroizing::new([byte; 32]))
}

#[test]
fn the_documents_xchacha20_poly1305_example_is_reproduced() {
    // draft-irtf-cfrg-xchacha-03, appendix A.3.1.
    let plain = b"Ladies and Gentlemen of the class of '99: If I could offer you \
only one tip for the future, sunscreen would be it.";
    let aad = hex("50515253c0c1c2c3c4c5c6c7");
    let key: Vec<u8> = (0x80..=0x9f).collect();
    let nonce: Vec<u8> = (0x40..=0x57).collect();
    let out = encrypt(
        key.as_slice().try_into().unwrap(),
        nonce.as_slice().try_into().unwrap(),
        &aad,
        plain,
    )
    .unwrap();
    assert_eq!(out.len(), plain.len() + 16);
    assert_eq!(out[..16], hex("bd6d179d3e83d43b9576579493c0e939"));
    assert_eq!(out[plain.len()..], hex("c0875924c1c7987947deafd8780acf49"));
}

#[test]
fn an_argon2id_example_of_rfc_9106_is_reproduced() {
    // RFC 9106, section 5.3.
    let out = argon2id(&[1; 32], &[2; 16], &[3; 8], &[4; 12], 32, 3, 4).unwrap();
    assert_eq!(
        out.to_vec(),
        hex("0d640df58d78766c08c037a34a8b53c9d01ef0452d75b65eb52520e96b01e659")
    );
}

#[test]
fn a_record_is_sealed_and_opened() {
    let k = keys(1);
    let sealed = k.seal(3, &7u64.to_be_bytes(), b"secret text").unwrap();
    assert_eq!(sealed.len(), NONCE + b"secret text".len() + 16);
    assert!(!sealed.windows(6).any(|w| w == b"secret"));
    let plain = k.open(3, &7u64.to_be_bytes(), &sealed).unwrap();
    assert_eq!(plain.as_slice(), b"secret text");
}

#[test]
fn two_seals_of_the_same_record_differ() {
    let k = keys(1);
    let a = k.seal(3, b"id", b"same").unwrap();
    let b = k.seal(3, b"id", b"same").unwrap();
    assert_ne!(a, b);
}

#[test]
fn a_changed_or_moved_record_is_refused() {
    let k = keys(1);
    let sealed = k.seal(3, b"id-1", b"secret text").unwrap();
    for at in [0, NONCE, sealed.len() - 1] {
        let mut bad = sealed.clone();
        bad[at] ^= 1;
        assert!(k.open(3, b"id-1", &bad).is_none(), "byte {at}");
    }
    // Under another number, in another table, with another key, cut short.
    assert!(k.open(3, b"id-2", &sealed).is_none());
    assert!(k.open(4, b"id-1", &sealed).is_none());
    assert!(keys(2).open(3, b"id-1", &sealed).is_none());
    assert!(k.open(3, b"id-1", &sealed[..NONCE + 3]).is_none());
    assert!(k.open(3, b"id-1", &[]).is_none());
}

#[test]
fn a_tag_hides_its_text_and_depends_on_the_key() {
    let k = keys(1);
    let tag = k.tag(1, b"C:\\photos\\a.png");
    assert_eq!(tag, k.tag(1, b"C:\\photos\\a.png"));
    assert_ne!(tag, k.tag(2, b"C:\\photos\\a.png"));
    assert_ne!(tag, k.tag(1, b"C:\\photos\\b.png"));
    assert_ne!(tag, keys(2).tag(1, b"C:\\photos\\a.png"));
    assert_ne!(tag, [0; 32]);
}

/// Argon2id with little memory, for the tests' speed.
fn quick() -> Cost {
    Cost { kib: 64, passes: 1 }
}

#[test]
fn each_kind_of_secret_wraps_and_unwraps_the_key() {
    let data = Zeroizing::new([9u8; 32]);
    let file = vec![5u8; 64];
    let secrets = [
        Secret::store(Zeroizing::new([7; 32])),
        Secret::password("correct horse"),
        Secret::key_file(&file).unwrap(),
        Secret::both("correct horse", &file).unwrap(),
    ];
    for secret in &secrets {
        let head = wrap(secret, &data, quick()).unwrap();
        assert_eq!(head.kind, secret.kind());
        assert!(!head.wrapped.windows(8).any(|w| w == [9u8; 8]));
        let back = unwrap(secret, &head).unwrap();
        assert_eq!(*back, *data);
    }
}

#[test]
fn a_wrong_secret_does_not_unwrap() {
    let data = Zeroizing::new([9u8; 32]);
    let file = vec![5u8; 64];
    let other_file = vec![6u8; 64];
    let head = wrap(&Secret::both("pw", &file).unwrap(), &data, quick()).unwrap();
    assert!(unwrap(&Secret::both("pw2", &file).unwrap(), &head).is_none());
    assert!(unwrap(&Secret::both("pw", &other_file).unwrap(), &head).is_none());
    assert!(unwrap(&Secret::password("pw"), &head).is_none());
    assert!(unwrap(&Secret::key_file(&file).unwrap(), &head).is_none());
    let head = wrap(&Secret::store(Zeroizing::new([7; 32])), &data, quick()).unwrap();
    assert!(unwrap(&Secret::store(Zeroizing::new([8; 32])), &head).is_none());
    assert!(unwrap(&Secret::password("pw"), &head).is_none());
}

#[test]
fn two_wraps_of_one_password_differ() {
    let data = Zeroizing::new([9u8; 32]);
    let a = wrap(&Secret::password("pw"), &data, quick()).unwrap();
    let b = wrap(&Secret::password("pw"), &data, quick()).unwrap();
    assert_ne!(a.salt, b.salt);
    assert_ne!(a.wrapped, b.wrapped);
}

#[test]
fn a_key_file_is_32_bytes_to_1_mb() {
    assert!(Secret::key_file(&[1; 31]).is_err());
    assert!(Secret::key_file(&[1; 32]).is_ok());
    assert!(Secret::key_file(&vec![1; MAX_KEY_FILE]).is_ok());
    assert!(Secret::key_file(&vec![1; MAX_KEY_FILE + 1]).is_err());
    assert!(Secret::both("", &[1; 32]).is_err());
}

#[test]
fn random_keys_differ() {
    assert_ne!(*random_key().unwrap(), *random_key().unwrap());
}

#[test]
fn a_kept_password_key_opens_only_the_key_it_was_made_for() {
    let data = Zeroizing::new([9u8; 32]);
    let file = vec![5u8; 64];
    let store = || Zeroizing::new([7u8; 32]);
    let head = wrap(
        &Secret::password("correct horse").with_store(store()),
        &data,
        quick(),
    )
    .unwrap();
    let key = || password_key("correct horse", &head).unwrap();
    assert!(!key().windows(7).any(|w| w == b"correct"));
    let kept = Secret::kept(key(), None).unwrap().with_store(store());
    assert_eq!(*unwrap(&kept, &head).unwrap(), *data);
    // Not without the computer's key, nor with a key file, nor for the
    // same password wrapped again.
    assert!(unwrap(&Secret::kept(key(), None).unwrap(), &head).is_none());
    let both = Secret::kept(key(), Some(&file))
        .unwrap()
        .with_store(store());
    assert!(unwrap(&both, &head).is_none());
    let again = wrap(
        &Secret::password("correct horse").with_store(store()),
        &data,
        quick(),
    )
    .unwrap();
    assert!(unwrap(&kept, &again).is_none());

    let head = wrap(
        &Secret::both("correct horse", &file).unwrap(),
        &data,
        quick(),
    )
    .unwrap();
    let key = password_key("correct horse", &head).unwrap();
    assert!(unwrap(&Secret::kept(key, Some(&file)).unwrap(), &head).is_some());
}

#[test]
fn keys_fill_whole_pages() {
    assert_eq!(align_of::<Keys>(), 4096);
    assert_eq!(size_of::<Keys>() % 4096, 0);
}
