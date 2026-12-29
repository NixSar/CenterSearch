use super::*;

#[test]
fn a_block_holds_its_entries() {
    let mut block = Block::new();
    assert_eq!(entries(&joined(&block)).unwrap(), []);
    block.insert(3, Zeroizing::new(b"three".to_vec()));
    block.insert(63, Zeroizing::new(Vec::new()));
    block.insert(0, Zeroizing::new(vec![7; 100_000]));
    let packed = squeezed(&joined(&block)).unwrap();
    assert!(packed.len() < 1000);
    let plain = unsqueezed(&packed).unwrap();
    assert_eq!(Opened(plain).block(), block);
}

#[test]
fn what_is_no_block_is_refused() {
    assert!(entries(&[]).is_none());
    assert!(entries(&[1, 0, 0, 0, 0, 9, 1]).is_none());
    assert!(unsqueezed(&[0, 0]).is_none());
    assert!(unsqueezed(&[0xFF; 40]).is_none());
    let mut cut = squeezed(&[5; 5000]).unwrap();
    cut[0..4].copy_from_slice(&6000u32.to_be_bytes());
    assert!(unsqueezed(&cut).is_none());
}

#[test]
fn a_file_and_its_block_find_each_other() {
    for n in [0, 1, 63, 64, 65, 6400, 1_000_000] {
        assert_eq!(id(n / MEMBERS, member(n)), n);
        assert_eq!(At::alone(n).file(), Some(n));
        assert_eq!(At::shared(n).file(), None);
        for at in [At::alone(n), At::shared(n)] {
            assert_eq!(At::of_key(&at.piece(9)), Some(at));
            let (from, to) = group_range(at.group);
            assert!(at.piece(0)[..] >= from[..] && at.piece(u16::MAX)[..] <= to[..]);
        }
    }
}
