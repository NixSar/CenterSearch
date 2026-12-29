use super::*;

const NONCE_A: [u8; NONCE] = [7; NONCE];
const NONCE_B: [u8; NONCE] = [8; NONCE];

/// Both sides' keys for the codes they hold.
fn keys(asks: &str, answers: &str, nonce: &[u8; NONCE]) -> (Psk, Psk) {
    let asking = ask_with(asks, nonce, &[1; 32]);
    let (point, answered) = answer_with(answers, nonce, &asking.point, &[2; 32]).unwrap();
    (asking.finish(&point).unwrap(), answered)
}

fn hex(text: &str) -> Vec<u8> {
    (0..text.len() / 2)
        .map(|i| u8::from_str_radix(&text[2 * i..2 * i + 2], 16).unwrap())
        .collect()
}

fn hex32(text: &str) -> [u8; 32] {
    hex(text).try_into().unwrap()
}

/// The example of the CPace document (draft-irtf-cfrg-cpace-21, appendix
/// B.3, CPACE-RISTR255-SHA512): every step gives the document's value.
#[test]
fn the_documents_example_is_reproduced() {
    let prs = b"Password";
    let ci = hex("0b415f696e69746961746f720b425f726573706f6e646572");
    let sid = hex("7e4b4791d6a8ef019b936c79fb7f2c57");
    let text = generator_text(prs, &ci, &sid);
    assert_eq!(text.len(), 170);
    assert_eq!(
        sha512(&text).to_vec(),
        hex(concat!(
            "da6d3ddc8802fca9058755ffd3ebde08a9c2c74945901a258482a288b6663af0",
            "6bf645c93cd1c51512307199c80e84908916d983b34af77205f90851a657ee27"
        ))
    );
    let g = generator(prs, &ci, &sid);
    assert_eq!(
        g.compress().to_bytes(),
        hex32("222b6b195fe84b1652badb6f6a3ae3d24341e7306967f0b8115b40d5698c7e56")
    );
    let number = |text| Scalar::from_bytes_mod_order(hex32(text));
    let ya = number("da3d23700a9e5699258aef94dc060dfda5ebb61f02a5ea77fad53f4ff0976d08");
    let yb = number("d2316b454718c35362d83d69df6320f38578ed5984651435e2949762d900b80d");
    let point_a = hex32("d6bac480f2c386c394efc7c47adb9925dcd2630b64f240c50f8d0eec482b9157");
    let point_b = hex32("3ea7e0b19560d7c0b0f5734f63b955286dfa8232b5ebe63324e2d9e7433f7258");
    assert_eq!((*g * ya).compress().to_bytes(), point_a);
    assert_eq!((*g * yb).compress().to_bytes(), point_b);
    let k = hex32("80b69a8a76457ab6a4d7f887a4bf6b55a2f80ac19c333f917a05fc9887c8b40f");
    assert_eq!(*shared(&ya, &point_b).unwrap(), k);
    assert_eq!(*shared(&yb, &point_a).unwrap(), k);
    assert_eq!(
        isk(&sid, &k, (&point_a, b"ADa"), (&point_b, b"ADb")).to_vec(),
        hex(concat!(
            "b69effbf61b51d56401c0f65601abe428de8206feaaf0e32198896dcae7b35cd",
            "2b38950a39dfd5d4a79164614c2984f7daa460b588c1e80c3fa2068af7900447"
        ))
    );
}

#[test]
fn the_same_code_gives_both_sides_the_same_key() {
    let (asked, answered) = keys("12345678", "12345678", &NONCE_A);
    // Both are of the kind that is wiped when dropped.
    let (asked, answered): (Psk, Psk) = (asked, answered);
    assert_eq!(asked, answered);
    assert_ne!(*asked, [0; 32]);
}

#[test]
fn another_code_gives_the_sides_different_keys() {
    let (asked, answered) = keys("12345678", "12345679", &NONCE_A);
    assert_ne!(asked, answered);
}

#[test]
fn another_nonce_gives_another_key() {
    let (a, _) = keys("12345678", "12345678", &NONCE_A);
    let (b, _) = keys("12345678", "12345678", &NONCE_B);
    assert_ne!(a, b);
}

#[test]
fn another_secret_number_gives_another_point_and_key() {
    let one = ask_with("12345678", &NONCE_A, &[1; 32]);
    let two = ask_with("12345678", &NONCE_A, &[3; 32]);
    assert_ne!(one.point, two.point);
}

#[test]
fn the_identity_point_is_refused_by_both_sides() {
    let zero = [0u8; 32];
    let asking = ask_with("12345678", &NONCE_A, &[1; 32]);
    assert!(asking.finish(&zero).is_err());
    assert!(answer_with("12345678", &NONCE_A, &zero, &[2; 32]).is_err());
}

#[test]
fn bytes_that_are_no_point_are_refused_by_both_sides() {
    let none = [0xff_u8; 32];
    let asking = ask_with("12345678", &NONCE_A, &[1; 32]);
    assert!(asking.finish(&none).is_err());
    assert!(answer_with("12345678", &NONCE_A, &none, &[2; 32]).is_err());
}

#[test]
fn a_length_is_written_as_leb128() {
    let mut out = Vec::new();
    lv(&mut out, &[9; 200]);
    assert_eq!(out[..2], [0xc8, 0x01]);
    assert_eq!(out.len(), 202);
    let mut short = Vec::new();
    lv(&mut short, b"ab");
    assert_eq!(short, [2, b'a', b'b']);
}

#[test]
fn the_code_and_its_padding_fill_the_first_hash_block() {
    let text = generator_text(b"12345678", CI, &NONCE_A);
    // The tag, the code and the zeros, each with its length, are one
    // SHA-512 block; the channel name and the nonce follow.
    assert_eq!(text[0] as usize, DSI.len());
    let zeros_at = 1 + DSI.len() + 1 + 8;
    assert_eq!(text[zeros_at] as usize, BLOCK - zeros_at - 1);
    assert!(text[zeros_at + 1..BLOCK].iter().all(|b| *b == 0));
    assert_eq!(text[BLOCK] as usize, CI.len());
    assert_eq!(text.len(), BLOCK + 1 + CI.len() + 1 + NONCE);
    assert!(text.ends_with(&NONCE_A));
}

#[test]
fn a_code_is_eight_digits_from_four_bytes_below_the_limit() {
    let mut bytes = [0xff_u8; 32];
    assert_eq!(code_from(&bytes), None);
    // 0x0000_3039 is 12345.
    bytes[4..8].copy_from_slice(&[0, 0, 0x30, 0x39]);
    assert_eq!(code_from(&bytes).as_deref(), Some("00012345"));
    // 4,200,000,000 itself is not taken.
    bytes[4..8].copy_from_slice(&4_200_000_000_u32.to_be_bytes());
    assert_eq!(code_from(&bytes), None);
    bytes[4..8].copy_from_slice(&4_199_999_999_u32.to_be_bytes());
    assert_eq!(code_from(&bytes).as_deref(), Some("99999999"));
}

#[test]
fn a_new_code_is_eight_digits_and_not_always_the_same() {
    let codes: Vec<Code> = (0..4).map(|_| new_code().unwrap()).collect();
    assert!(
        codes
            .iter()
            .all(|c| plain_code(c).as_deref() == Some(c.as_str()))
    );
    assert!(codes.iter().any(|c| *c != codes[0]));
}

#[test]
fn a_typed_code_is_read_with_or_without_its_dash() {
    assert_eq!(plain_code("1234-5678").as_deref(), Some("12345678"));
    assert_eq!(plain_code(" 1234 5678 ").as_deref(), Some("12345678"));
    assert_eq!(plain_code("12345678").as_deref(), Some("12345678"));
    assert_eq!(plain_code("1234567"), None);
    assert_eq!(plain_code("123456789"), None);
    assert_eq!(plain_code("1234-567a"), None);
    assert_eq!(plain_code("١٢٣٤٥٦٧٨"), None);
}
