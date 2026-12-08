//! The parser on hand-built buffers: on every system, no kernel involved.

use std::time::{Duration, UNIX_EPOCH};

use crate::layout::*;
use crate::{Facts, Found, Kind};

/// One record built the way the call lays it out.
#[derive(Clone)]
pub(crate) struct Record {
    common: u32,
    file: u32,
    error: u32,
    name: Vec<u8>,
    dev: i32,
    kind: u32,
    modified: (i64, i64),
    ino: u64,
    links: u32,
    allocated: i64,
    /// Added to the name's offset, to point it elsewhere.
    shift: i32,
    /// Replaces the length the record would have.
    length: Option<u32>,
}

pub(crate) fn file(name: &str) -> Record {
    Record {
        common: COMMON & !CMN_ERROR,
        file: FILE,
        error: 0,
        name: name.as_bytes().to_vec(),
        dev: 0x0100_0011,
        kind: 1,
        modified: (1_700_000_000, 123_456_789),
        ino: 42,
        links: 1,
        allocated: 8192,
        shift: 0,
        length: None,
    }
}

pub(crate) fn folder(name: &str) -> Record {
    Record {
        kind: 2,
        file: 0,
        ..file(name)
    }
}

impl Record {
    pub(crate) fn bytes(&self) -> Vec<u8> {
        let has = |bit| self.common & bit != 0;
        let mut fixed = Vec::new();
        for set in [self.common, 0, 0, self.file, 0] {
            fixed.extend(set.to_ne_bytes());
        }
        if has(CMN_ERROR) {
            fixed.extend(self.error.to_ne_bytes());
        }
        let name_field = 4 + fixed.len();
        // The name's reference, filled in once the fixed part's size is known.
        let reference = fixed.len();
        fixed.extend([0; 8]);
        if has(CMN_DEVID) {
            fixed.extend(self.dev.to_ne_bytes());
        }
        if has(CMN_OBJTYPE) {
            fixed.extend(self.kind.to_ne_bytes());
        }
        if has(CMN_MODTIME) {
            fixed.extend(self.modified.0.to_ne_bytes());
            fixed.extend(self.modified.1.to_ne_bytes());
        }
        if has(CMN_FILEID) {
            fixed.extend(self.ino.to_ne_bytes());
        }
        if self.file & FILE_LINKCOUNT != 0 {
            fixed.extend(self.links.to_ne_bytes());
        }
        if self.file & FILE_ALLOCSIZE != 0 {
            fixed.extend(self.allocated.to_ne_bytes());
        }
        let name_at = 4 + fixed.len();
        let offset = (name_at - name_field) as i32 + self.shift;
        let mut name = self.name.clone();
        name.push(0);
        fixed[reference..reference + 4].copy_from_slice(&offset.to_ne_bytes());
        fixed[reference + 4..reference + 8].copy_from_slice(&(name.len() as u32).to_ne_bytes());
        fixed.extend(name);
        // Groups start 8-byte aligned.
        while (4 + fixed.len()) % 8 != 0 {
            fixed.push(0);
        }
        let length = self.length.unwrap_or(4 + fixed.len() as u32);
        let mut out = length.to_ne_bytes().to_vec();
        out.extend(fixed);
        out
    }
}

fn parse_all(records: &[Record]) -> Result<Vec<(Vec<u8>, Found)>, Malformed> {
    let mut buf: Vec<u8> = records.iter().flat_map(Record::bytes).collect();
    // Room after the records, as in the real buffer.
    buf.resize(buf.len() + 64, 0xAA);
    parse_buf(&buf, records.len())
}

fn parse_buf(buf: &[u8], count: usize) -> Result<Vec<(Vec<u8>, Found)>, Malformed> {
    let mut out = Vec::new();
    parse(buf, count, &mut out)?;
    Ok(out
        .into_iter()
        .map(|raw| (buf[raw.name].to_vec(), raw.found))
        .collect())
}

#[test]
fn a_file_and_a_folder_are_read_with_every_fact() {
    let got = parse_all(&[file("a.txt"), folder("sub")]).unwrap();
    assert_eq!(
        got,
        vec![
            (
                b"a.txt".to_vec(),
                Found::File(Facts {
                    disk_size: 8192,
                    modified: UNIX_EPOCH + Duration::new(1_700_000_000, 123_456_789),
                    links: 1,
                    dev: 0x0100_0011,
                    ino: 42,
                })
            ),
            (b"sub".to_vec(), Found::Folder),
        ]
    );
}

#[test]
fn an_error_field_of_zero_is_no_error_and_any_other_asks_the_old_way() {
    let mut fine = file("fine");
    fine.common |= CMN_ERROR;
    let mut failed = file("failed");
    failed.common |= CMN_ERROR;
    failed.error = 13;
    let got = parse_all(&[fine, failed]).unwrap();
    assert!(matches!(got[0].1, Found::File(_)));
    assert_eq!(got[1], (b"failed".to_vec(), Found::AskTheOldWay(None)));
}

#[test]
fn links_others_and_files_missing_a_fact_ask_the_old_way() {
    let link = Record {
        kind: 5,
        file: 0,
        ..file("link")
    };
    let fifo = Record {
        kind: 7,
        file: 0,
        ..file("fifo")
    };
    let mut no_size = file("no size");
    no_size.file = FILE_LINKCOUNT;
    let mut no_time = file("no time");
    no_time.common &= !CMN_MODTIME;
    let mut no_type = file("no type");
    no_type.common &= !CMN_OBJTYPE;
    let mut bad_nanos = file("bad nanos");
    bad_nanos.modified.1 = 1_000_000_000;
    let mut negative = file("negative size");
    negative.allocated = -1;
    let got = parse_all(&[link, fifo, no_size, no_time, no_type, bad_nanos, negative]).unwrap();
    let found: Vec<Found> = got.into_iter().map(|(_, found)| found).collect();
    assert_eq!(
        found,
        vec![
            Found::AskTheOldWay(Some(Kind::Link)),
            Found::AskTheOldWay(Some(Kind::Other)),
            Found::AskTheOldWay(Some(Kind::File)),
            Found::AskTheOldWay(Some(Kind::File)),
            Found::AskTheOldWay(None),
            Found::AskTheOldWay(Some(Kind::File)),
            Found::AskTheOldWay(Some(Kind::File)),
        ]
    );
}

#[test]
fn dot_and_dot_dot_are_left_out() {
    let got = parse_all(&[folder("."), folder(".."), folder("..."), file(".a")]).unwrap();
    let names: Vec<&[u8]> = got.iter().map(|(name, _)| name.as_slice()).collect();
    assert_eq!(names, vec![b"...".as_slice(), b".a"]);
}

#[test]
fn a_device_number_keeps_its_sign_as_std_widens_it() {
    let mut negative = file("n");
    negative.dev = -2;
    let got = parse_all(&[negative]).unwrap();
    let Found::File(facts) = got[0].1 else {
        panic!("{:?}", got[0].1)
    };
    assert_eq!(facts.dev, (-2i32) as u64);
}

#[test]
fn a_time_before_1970_is_read_as_std_reads_it() {
    let mut old = file("old");
    old.modified = (-2, 500_000_000);
    let got = parse_all(&[old]).unwrap();
    let Found::File(facts) = got[0].1 else {
        panic!()
    };
    assert_eq!(facts.modified, UNIX_EPOCH - Duration::from_millis(1500));
}

#[test]
fn a_truncated_record_is_an_error() {
    let bytes = file("a").bytes();
    for cut in [0, 3, 4, 20, 30, bytes.len() - 1] {
        assert_eq!(
            parse_buf(&bytes[..cut], 1),
            Err(Malformed::PastBuffer),
            "cut at {cut}"
        );
    }
}

#[test]
fn a_length_of_zero_or_too_short_for_its_set_is_an_error() {
    for length in [0, 4, 23] {
        let record = Record {
            length: Some(length),
            ..file("a")
        };
        assert_eq!(parse_all(&[record]), Err(Malformed::BadLength), "{length}");
    }
}

#[test]
fn a_length_too_short_for_its_attributes_is_an_error() {
    let record = Record {
        length: Some(40),
        ..file("a")
    };
    assert_eq!(parse_all(&[record]), Err(Malformed::Truncated));
}

#[test]
fn a_length_past_the_buffer_is_an_error() {
    let record = Record {
        length: Some(100_000),
        ..file("a")
    };
    assert_eq!(parse_all(&[record]), Err(Malformed::PastBuffer));
    let record = Record {
        length: Some(u32::MAX),
        ..file("a")
    };
    assert_eq!(parse_all(&[record]), Err(Malformed::PastBuffer));
}

#[test]
fn more_records_than_the_buffer_holds_is_an_error() {
    let mut buf = file("a").bytes();
    buf.extend([0; 8]);
    // The second record's length reads 0.
    assert_eq!(parse_buf(&buf, 2), Err(Malformed::BadLength));
    let buf = file("a").bytes();
    assert_eq!(parse_buf(&buf, 2), Err(Malformed::PastBuffer));
}

#[test]
fn a_name_offset_outside_the_record_is_an_error() {
    for shift in [-1000, -1, 1000, i32::MAX - 100, i32::MIN] {
        let record = Record {
            shift,
            ..file("name")
        };
        let got = parse_all(&[record]);
        assert!(
            matches!(got, Err(Malformed::NameOutside) | Err(Malformed::BadName)),
            "{shift}: {got:?}"
        );
    }
    // Pointing back into the fixed part.
    let record = Record {
        shift: -8,
        ..file("name")
    };
    assert_eq!(parse_all(&[record]), Err(Malformed::NameOutside));
    // Past the record's end, though inside the buffer.
    let record = Record {
        shift: 8,
        ..file("name")
    };
    assert_eq!(parse_all(&[record]), Err(Malformed::NameOutside));
}

#[test]
fn a_name_that_is_empty_or_not_terminated_is_an_error() {
    assert_eq!(parse_all(&[file("")]), Err(Malformed::BadName));
    assert_eq!(parse_all(&[file("a\0b")]), Err(Malformed::BadName));
    // One byte on, the name's last byte is not its NUL.
    let mut bytes = file("abcdefgh").bytes();
    let at = bytes.iter().rposition(|b| *b == b'h').unwrap();
    bytes[at + 1] = b'i';
    assert_eq!(parse_buf(&bytes, 1), Err(Malformed::BadName));
}

#[test]
fn an_attribute_that_was_not_asked_for_is_an_error() {
    let mut record = file("a");
    record.common |= 0x0000_0004; // ATTR_CMN_FSID
    assert_eq!(parse_all(&[record]), Err(Malformed::Unasked));
    let mut record = file("a");
    record.file |= 0x0000_0002; // ATTR_FILE_TOTALSIZE
    assert_eq!(parse_all(&[record]), Err(Malformed::Unasked));
    let mut record = file("a");
    record.common &= !CMN_NAME;
    assert_eq!(parse_all(&[record]), Err(Malformed::NoName));
}

#[test]
fn any_buffer_is_an_answer_or_an_error_never_a_panic() {
    // Every length and byte value at each position of a real record.
    let bytes = [file("abc").bytes(), folder("d").bytes()].concat();
    for at in 0..bytes.len() {
        for value in [0u8, 1, 7, 0x7F, 0x80, 0xFF] {
            let mut changed = bytes.clone();
            changed[at] = value;
            let _ = parse_buf(&changed, 2);
            let _ = parse_buf(&changed[..at], 2);
        }
    }
}
