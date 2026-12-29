//! Against the values the standards publish.

use super::*;

fn hex(text: &str) -> Vec<u8> {
    let digits: Vec<u8> = text.bytes().filter(|b| *b != b' ').collect();
    let pair = |p: &[u8]| u8::from_str_radix(std::str::from_utf8(p).unwrap(), 16).unwrap();
    digits.chunks(2).map(pair).collect()
}

fn key(text: &str) -> Key {
    hex(text).try_into().unwrap()
}

#[test]
fn md4_as_in_rfc_1320() {
    for (text, hash) in [
        ("", "31d6cfe0d16ae931b73c59d7e0c089c0"),
        ("abc", "a448017aaf21d8525fc10ae87aa6729d"),
        ("message digest", "d9130a8164549fe818874806e1c7014b"),
        (
            "12345678901234567890123456789012345678901234567890123456789012345678901234567890",
            "e33b4ddc9c38f2199c3e7b164fcc0536",
        ),
    ] {
        assert_eq!(md4(text.as_bytes()).to_vec(), hex(hash), "{text}");
    }
}

#[test]
fn cmac_as_in_rfc_4493() {
    let k = key("2b7e151628aed2a6abf7158809cf4f3c");
    let text = hex(
        "6bc1bee22e409f96e93d7e117393172a ae2d8a571e03ac9c9eb76fac45af8e51
         30c81c46a35ce411e5fbc1191a0a52ef f69f2445df4f9b17ad2b417be66c3710"
            .replace(['\n'], "")
            .as_str(),
    );
    for (len, mac) in [
        (0, "bb1d6929e95937287fa37d129b756746"),
        (16, "070a16b46b4d4144f79bdd9dd04a287c"),
        (40, "dfa66747de9ae63030ca32611497c827"),
        (64, "51f0bebf7e3b9d92fc49741779363cfe"),
    ] {
        assert_eq!(cmac(&k, &[&text[..len]]).to_vec(), hex(mac), "{len}");
        // The same however it is cut.
        let (a, b) = text[..len].split_at(len / 3);
        assert_eq!(cmac(&k, &[a, &[], b]).to_vec(), hex(mac), "{len}");
    }
}

#[test]
fn ccm_as_in_sp_800_38c() {
    let k = key("404142434445464748494a4b4c4d4e4f");
    let bytes = |from: u8, n: u8| (from..from + n).collect::<Vec<u8>>();
    let examples = [
        (7, 8, 4, 4, "7162015b", "4dac255d"),
        (
            8,
            16,
            16,
            6,
            "d2a1f0e051ea5f62081a7792073d593d",
            "1fc64fbfaccd",
        ),
    ];
    for (nonce, aad, text, tag_len, sealed, tag) in examples {
        let (nonce, aad, text) = (bytes(0x10, nonce), bytes(0, aad), bytes(0x20, text));
        let made = ccm_tag(&k, &nonce, &aad, &text, tag_len);
        assert_eq!(made[..tag_len], hex(tag));
        let mut out = text.clone();
        ccm_stream(&k, &nonce, &mut out);
        assert_eq!(out, hex(sealed));
    }
}

#[test]
fn what_is_encrypted_opens_unless_it_was_changed() {
    let (k, nonce) = (key("000102030405060708090a0b0c0d0e0f"), [7; 16]);
    for cipher in [Cipher::Ccm, Cipher::Gcm] {
        for len in [0, 1, 16, 100] {
            let text = vec![9; len];
            let (mut sealed, tag) = cipher.seal(&k, &nonce, b"head", &text);
            assert_eq!(sealed.len(), len);
            let open = |sealed: &[u8], aad: &[u8]| cipher.open(&k, &nonce, aad, sealed, &tag);
            assert_eq!(open(&sealed, b"head"), Some(text));
            assert_eq!(open(&sealed, b"heat"), None);
            if len > 0 {
                sealed[len - 1] ^= 1;
                assert_eq!(open(&sealed, b"head"), None);
            }
        }
    }
}
