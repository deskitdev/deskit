//! Handing over a buffer at a time, from hand-built buffers: on every
//! system, no kernel involved. What each test feeds is a list of what the
//! call would do, one step per call.

use std::io;

use crate::layout::Raw;
use crate::layout_tests::{file, folder};
use crate::stream::stream;
use crate::{Error, Failed, Malformed};

/// What one call of the source does.
enum Step {
    /// Fills the buffer with these records, saying this many.
    Records(Vec<u8>, usize),
    /// Fails with this error.
    Fails(io::ErrorKind),
}

fn records(names: &[&str]) -> Step {
    let bytes: Vec<u8> = names
        .iter()
        .flat_map(|name| match name.strip_suffix('/') {
            Some(name) => folder(name).bytes(),
            None => file(name).bytes(),
        })
        .collect();
    Step::Records(bytes, names.len())
}

/// `step` with the length field of its record after the first `good` made
/// 0, so the buffer does not hold together from there.
fn broken_after(mut step: Step, good: usize) -> Step {
    let Step::Records(bytes, count) = &mut step else {
        unreachable!()
    };
    let mut at = 0;
    for _ in 0..good {
        at += u32::from_ne_bytes(bytes[at..at + 4].try_into().unwrap()) as usize;
    }
    bytes[at..at + 4].copy_from_slice(&0u32.to_ne_bytes());
    assert!(good < *count);
    step
}

/// Feeds `steps`, then says there is no more. Returns the names handed
/// over, in order, how many calls were made, the answer, and the scratch
/// list as it was left.
fn run(steps: Vec<Step>) -> (Vec<String>, usize, Result<usize, Failed>, Vec<Raw>) {
    let mut buf = vec![0xAAu8; 64 * 1024];
    let mut raw = Vec::new();
    let mut steps = steps.into_iter();
    let mut calls = 0;
    let mut names = Vec::new();
    let answer = stream(
        &mut buf,
        &mut raw,
        |buf| {
            calls += 1;
            match steps.next() {
                None => Ok(0),
                Some(Step::Fails(kind)) => Err(io::Error::from(kind)),
                Some(Step::Records(bytes, count)) => {
                    buf[..bytes.len()].copy_from_slice(&bytes);
                    // What was in the buffer before stays past the records.
                    Ok(count)
                }
            }
        },
        |entry| names.push(String::from_utf8(entry.name_bytes().to_vec()).unwrap()),
    );
    (names, calls, answer, raw)
}

#[test]
fn every_buffer_is_handed_over_in_turn_and_each_entry_once() {
    let (names, calls, answer, raw) = run(vec![
        records(&["a", "b/", ".", ".."]),
        records(&["c", "d", "e/"]),
        records(&["f"]),
    ]);
    assert_eq!(names, ["a", "b", "c", "d", "e", "f"]);
    assert_eq!(calls, 4);
    assert_eq!(answer.unwrap(), 6);
    assert!(raw.is_empty());
}

#[test]
fn an_interrupted_call_is_made_again() {
    let (names, _, answer, _) = run(vec![
        records(&["a"]),
        Step::Fails(io::ErrorKind::Interrupted),
        records(&["b"]),
    ]);
    assert_eq!(names, ["a", "b"]);
    assert_eq!(answer.unwrap(), 2);
}

#[test]
fn a_malformed_first_buffer_hands_over_nothing_and_may_be_read_with_std() {
    // Its first two records are good: still none of the buffer goes out.
    let (names, calls, answer, raw) = run(vec![
        broken_after(records(&["a", "b", "c"]), 2),
        records(&["d"]),
    ]);
    assert!(names.is_empty());
    assert_eq!(calls, 1);
    let failed = answer.unwrap_err();
    assert!(matches!(
        failed.error,
        Error::Malformed(Malformed::BadLength)
    ));
    assert_eq!(failed.handed_over, 0);
    assert!(failed.read_with_std());
    assert!(raw.is_empty());
}

#[test]
fn a_failed_first_call_hands_over_nothing_and_may_be_read_with_std() {
    let (names, _, answer, _) = run(vec![Step::Fails(io::ErrorKind::PermissionDenied)]);
    assert!(names.is_empty());
    let failed = answer.unwrap_err();
    assert!(matches!(failed.error, Error::Unsupported(_)));
    assert_eq!(failed.handed_over, 0);
    assert!(failed.read_with_std());
}

#[test]
fn a_malformed_later_buffer_says_how_many_were_handed_over_and_not_to_read_again() {
    let (names, calls, answer, raw) = run(vec![
        records(&["a", "b/", "."]),
        records(&["c"]),
        broken_after(records(&["d", "e"]), 1),
        records(&["f"]),
    ]);
    // The first two buffers' entries, once each; nothing of the bad one.
    assert_eq!(names, ["a", "b", "c"]);
    assert_eq!(calls, 3);
    let failed = answer.unwrap_err();
    assert!(matches!(
        failed.error,
        Error::Malformed(Malformed::BadLength)
    ));
    assert_eq!(failed.handed_over, 3);
    assert!(!failed.read_with_std());
    assert!(failed.to_string().contains("after 3 entries"), "{failed}");
    assert!(raw.is_empty());
}

#[test]
fn a_failed_later_call_says_how_many_were_handed_over_and_not_to_read_again() {
    let (names, _, answer, _) = run(vec![
        records(&["a", "b"]),
        Step::Fails(io::ErrorKind::Other),
    ]);
    assert_eq!(names, ["a", "b"]);
    let failed = answer.unwrap_err();
    assert!(matches!(failed.error, Error::Unsupported(_)));
    assert_eq!(failed.handed_over, 2);
    assert!(!failed.read_with_std());
}

#[test]
fn only_dot_and_dot_dot_before_a_failure_is_nothing_handed_over() {
    let (names, _, answer, _) = run(vec![
        records(&[".", ".."]),
        Step::Fails(io::ErrorKind::Other),
    ]);
    assert!(names.is_empty());
    let failed = answer.unwrap_err();
    assert_eq!(failed.handed_over, 0);
    assert!(failed.read_with_std());
}

#[test]
fn the_scratch_list_never_holds_more_than_one_buffer() {
    // A thousand buffers of fifty entries: the list holds fifty at a time.
    let steps: Vec<Step> = (0..1000)
        .map(|i| {
            let names: Vec<String> = (0..50).map(|j| format!("{i}-{j}")).collect();
            let names: Vec<&str> = names.iter().map(String::as_str).collect();
            records(&names)
        })
        .collect();
    let mut buf = vec![0u8; 64 * 1024];
    let mut raw = Vec::new();
    let mut steps = steps.into_iter();
    let mut most = 0;
    let answer = stream(
        &mut buf,
        &mut raw,
        |buf| match steps.next() {
            Some(Step::Records(bytes, count)) => {
                buf[..bytes.len()].copy_from_slice(&bytes);
                Ok(count)
            }
            _ => Ok(0),
        },
        |_| most += 1,
    );
    assert_eq!(answer.unwrap(), 50_000);
    assert_eq!(most, 50_000);
    assert!(raw.capacity() <= 64, "{}", raw.capacity());
}
