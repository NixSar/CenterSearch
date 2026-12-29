//! Against the example in MS-NLMP, 4.2.4.

use super::*;

const USER: User = User {
    name: "User",
    domain: "Domain",
    password: "Password",
};

/// The names of the domain and the server of the example.
fn info() -> Vec<u8> {
    let mut out = vec![2, 0, 12, 0];
    out.extend(utf16("Domain"));
    out.extend([1, 0, 12, 0]);
    out.extend(utf16("Server"));
    out.extend([0; 4]);
    out
}

fn message(info: &[u8]) -> Vec<u8> {
    let mut out = SIGNATURE.to_vec();
    out.extend(2u32.to_le_bytes());
    out.extend([0; 8]);
    out.extend(FLAGS.to_le_bytes());
    out.extend([0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef]);
    out.extend([0; 8]);
    out.extend((info.len() as u16).to_le_bytes());
    out.extend((info.len() as u16).to_le_bytes());
    out.extend(48u32.to_le_bytes());
    out.extend(info);
    out
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[test]
fn the_published_example_gives_the_published_keys() {
    assert_eq!(hex(&*user_key(&USER)), "0c868a403bfd7a93a3001ef22ef02e3f");
    let challenge = challenge(&message(&info())).unwrap();
    let (proof, session) = proof(&USER, &challenge, [0; 8], [0xaa; 8]);
    assert_eq!(hex(&proof[..16]), "68cd0ab851e51c96aabc927bebef6a1c");
    assert_eq!(hex(&*session), "8de40ccadbc14a82f15cb0ad0de95ca3");
}

#[test]
fn the_servers_clock_is_taken_when_it_sends_one() {
    let mut info = vec![7, 0, 8, 0, 1, 2, 3, 4, 5, 6, 7, 8];
    info.extend([0; 4]);
    // Also inside another wrapping.
    let wrapped = [&b"wrapping"[..], &message(&info)].concat();
    let known = challenge(&wrapped).unwrap();
    assert_eq!(known.time, Some([1, 2, 3, 4, 5, 6, 7, 8]));
    let (sent, key) = answer(&known, Some(&USER), 9, [0; 8]);
    assert!(sent.windows(8).any(|w| w == [1, 2, 3, 4, 5, 6, 7, 8]));
    assert!(key.is_some());
}

#[test]
fn a_sign_in_without_a_user_has_no_key() {
    let known = challenge(&message(&info())).unwrap();
    let (sent, key) = answer(&known, None, 9, [0; 8]);
    assert!(key.is_none());
    assert_eq!(sent.u32(60).unwrap() & ANONYMOUS, ANONYMOUS);
    assert_eq!(sent.len(), 65);
}

#[test]
fn a_damaged_message_is_no_challenge() {
    let whole = message(&info());
    for len in 0..whole.len() {
        assert!(challenge(&whole[..len]).is_none(), "{len}");
    }
    // Lengths that lead out of the details.
    let odd = message(&[7, 0, 255, 255, 1, 2]);
    assert!(challenge(&odd).unwrap().time.is_none());
}
