use super::*;

fn region(buf: &mut [u8], rows: usize, row_bytes: usize) -> SlotRegion {
    unsafe { SlotRegion::new(buf.as_mut_ptr(), rows, row_bytes) }
}

#[test]
fn single_round_zeroes_only_target_slot() {
    let mut buf = vec![0u8; 3 * 8];
    let r = region(&mut buf, 3, 8);
    assert_eq!(r.rows(), 3);
    assert_eq!(r.row_bytes(), 8);
    r.write_slot(1, &[1, 2, 3, 4]).unwrap();
    assert_eq!(&buf[0..8], &[0u8; 8]);
    assert_eq!(&buf[8..16], &[1, 2, 3, 4, 0, 0, 0, 0]);
    assert_eq!(&buf[16..24], &[0u8; 8]);
    // Second round overwrites only target slot with a different pattern.
    r.write_slot(0, &[9u8; 8]).unwrap();
    assert_eq!(&buf[0..8], &[9u8; 8]);
    assert_eq!(&buf[8..16], &[1, 2, 3, 4, 0, 0, 0, 0]);
    assert_eq!(r.read_slot(0).unwrap(), vec![9u8; 8]);
    assert_eq!(r.slot_slice(1).unwrap(), &[1, 2, 3, 4, 0, 0, 0, 0]);
}

#[test]
fn boundary_checks_never_write() {
    let mut buf = vec![0u8; 16];
    let r = region(&mut buf, 2, 8);
    assert_eq!(
        r.write_slot(-1, b"x"),
        Err(SlotError::OutOfRange { slot: -1, rows: 2 })
    );
    assert_eq!(
        r.write_slot(2, b"x"),
        Err(SlotError::OutOfRange { slot: 2, rows: 2 })
    );
    assert_eq!(
        r.write_slot(0, &[1u8; 9]),
        Err(SlotError::TooLarge {
            len: 9,
            row_bytes: 8
        })
    );
    assert_eq!(
        r.read_slot(-1),
        Err(SlotError::OutOfRange { slot: -1, rows: 2 })
    );
    assert_eq!(
        r.read_slot(2),
        Err(SlotError::OutOfRange { slot: 2, rows: 2 })
    );
    assert_eq!(
        r.slot_slice(5),
        Err(SlotError::OutOfRange { slot: 5, rows: 2 })
    );
    assert!(buf.iter().all(|b| *b == 0));
    // Error Display branches.
    assert!(SlotError::NoRegion.to_string().contains("not initialized"));
    assert!(SlotError::OutOfRange { slot: 1, rows: 1 }
        .to_string()
        .contains("out of range"));
    assert!(SlotError::TooLarge {
        len: 2,
        row_bytes: 1
    }
    .to_string()
    .contains("exceeds"));
}
