//! Screen pixels to the units `MOUSEEVENTF_ABSOLUTE` takes. Apart from `win`, so that its test runs on every system.

/// Windows splits the screen into 65536 units and puts the pointer on pixel `units * extent / 65536`, rounded down. So the units are
/// rounded up here: rounded down they fall just short of the pixel, and the pointer lands one up and to the left.
///
/// `v` comes from the remote peer unchecked, so scale in i64 to avoid overflow, and clamp to the 0..=65535 range.
/// `extent` is 0 when the virtual screen metrics are unavailable.
pub(crate) fn to_absolute(v: i32, origin: i32, extent: i32) -> Option<i32> {
    if extent <= 0 {
        return None;
    }
    let extent = extent as i64;
    let units = ((v as i64 - origin as i64) * 65536 + extent - 1).div_euclid(extent);
    Some(units.clamp(0, 65535) as i32)
}

#[cfg(test)]
mod tests {
    use super::to_absolute;

    /// What Windows does with the units, as seen on the test PC (1024x768: 307 became 306 before the fix).
    fn lands_on(v: i32, origin: i32, extent: i32) -> i32 {
        (to_absolute(v, origin, extent).unwrap() as i64 * extent as i64 / 65536) as i32 + origin
    }

    #[test]
    fn every_pixel_is_reached_corners_included() {
        for (w, h) in [(1024, 768), (1366, 768), (1920, 1080), (3840, 2160)] {
            // Origins other than 0: a second screen to the left or above.
            for origin in [0, -1920, 500] {
                for extent in [w, h] {
                    for v in origin..origin + extent {
                        assert_eq!(lands_on(v, origin, extent), v, "extent {extent} origin {origin}");
                    }
                }
            }
        }
    }

    #[test]
    fn outside_the_screen_is_held_at_its_edge() {
        for v in [i32::MIN, -1] {
            assert_eq!(lands_on(v, 0, 1366), 0);
        }
        for v in [1366, i32::MAX] {
            assert_eq!(lands_on(v, 0, 1366), 1365);
        }
        assert_eq!(to_absolute(5, 0, 0), None);
    }
}
