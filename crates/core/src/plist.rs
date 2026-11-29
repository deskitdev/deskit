//! Reading property lists with the system's own tool, which understands
//! both the text and the binary form.

use std::ffi::OsStr;
use std::path::Path;

use crate::program::{self, Ran};

pub(crate) const PLUTIL: &str = "/usr/bin/plutil";

/// What asking a property list for one key came to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Value {
    Found(String),
    /// The file is a property list and has nothing at that key.
    Absent,
    /// The file could not be read as a property list, or the tool failed.
    Unreadable,
}

/// One value from a property list. `key` may be a path such as
/// `ProgramArguments.0`.
pub(crate) fn read(file: &Path, key: &str) -> Value {
    let args: [&OsStr; 6] = [
        "-extract".as_ref(),
        key.as_ref(),
        "raw".as_ref(),
        "-o".as_ref(),
        "-".as_ref(),
        file.as_os_str(),
    ];
    match program::run(PLUTIL, &args, None, program::LIMIT) {
        Ok(ran) => parse_extract(&ran),
        Err(_) => Value::Unreadable,
    }
}

/// One value from a property list, or `None` if it is not there.
pub(crate) fn value(file: &Path, key: &str) -> Option<String> {
    match read(file, key) {
        Value::Found(value) => Some(value),
        Value::Absent | Value::Unreadable => None,
    }
}

/// Reads the answer of `plutil -extract KEY raw -o -`.
///
/// A missing key and a file that is not a property list both end in
/// failure; only the message tells them apart. Anything that is not clearly
/// a missing key counts as unreadable, the answer that claims least.
pub(crate) fn parse_extract(ran: &Ran) -> Value {
    if ran.success {
        let value = ran.stdout.trim();
        return if value.is_empty() {
            Value::Absent
        } else {
            Value::Found(value.to_string())
        };
    }
    let said = format!("{}{}", ran.stdout, ran.stderr);
    if said.contains("No value at that key path") {
        Value::Absent
    } else {
        Value::Unreadable
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ran(success: bool, stdout: &str, stderr: &str) -> Ran {
        Ran {
            success,
            stdout: stdout.into(),
            stderr: stderr.into(),
        }
    }

    /// The messages are those plutil printed on macOS 26 for a file with
    /// the key, an empty dictionary, a file of plain text, an empty file
    /// and a file the user may not open.
    #[test]
    fn a_missing_key_is_told_apart_from_a_file_that_cannot_be_read() {
        assert_eq!(
            parse_extract(&ran(true, "/bin/sh\n", "")),
            Value::Found("/bin/sh".into())
        );
        assert_eq!(parse_extract(&ran(true, "\n", "")), Value::Absent);
        let absent = "empty.plist: Could not extract value, error: No value at that key path \
                      or invalid key path: Program\n";
        assert_eq!(parse_extract(&ran(false, absent, "")), Value::Absent);
        assert_eq!(parse_extract(&ran(false, "", absent)), Value::Absent);
        for unreadable in [
            "bad.plist: Property List error: Unexpected character t at line 1 / JSON error: \
             JSON text did not start with array or object and option to allow fragments not \
             set. around line 1, column 0.\n",
            "zero.plist: Property List error: Cannot parse a NULL or zero-length data / JSON \
             error: Unable to parse empty data.\n",
            "locked.plist: (The file “locked.plist” couldn’t be opened because you don’t have \
             permission to view it.)\n",
            "",
        ] {
            assert_eq!(
                parse_extract(&ran(false, unreadable, "")),
                Value::Unreadable,
                "{unreadable}"
            );
        }
    }
}
