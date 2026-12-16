// SPDX-License-Identifier: AGPL-3.0-only
//! The commit this host was built from, as viewers are told it, so they can be offered exactly this source.

/// What a build says when nothing vouches for its commit.
pub const UNCOMMITTED: &str = "uncommitted";

/// `stamp` is what the build was given (rustdesk/build.rs). Anything but one full lowercase commit id is no commit.
pub fn reported(stamp: &str) -> &str {
    if stamp.len() == 40 && stamp.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        stamp
    } else {
        UNCOMMITTED
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_full_commit_id_is_reported_as_one() {
        let id = "0123456789abcdef0123456789abcdef01234567";
        assert_eq!(reported(id), id);
        for bad in ["", "uncommitted", "0123456", &id[1..], &format!("{id}0"), &format!("{id}-dirty"), &format!("{id}\n"), &id.to_uppercase(), "$Format:%H$"] {
            assert_eq!(reported(bad), UNCOMMITTED, "{bad:?}");
        }
    }
}
