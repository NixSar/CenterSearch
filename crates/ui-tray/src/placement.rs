//! Where the window opens (Settings > General): at its saved size and
//! place, or centered on the work area at 60% of its width and height.

/// A rectangle on the screen, in pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Area {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

/// Where the window opens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place {
    /// At the saved size and place.
    Saved,
    /// [`centered`] on the work area.
    Centered,
}

/// The window's share of the work area's width and height.
const SHARE_TENTHS: i64 = 6;

/// 60% of the work area's width and height, centered, leaving 20% on
/// each side; whole pixels.
pub fn centered(work: Area) -> Area {
    let part = |n: i32| ((i64::from(n.max(0)) * SHARE_TENTHS + 5) / 10) as i32;
    let (width, height) = (part(work.width), part(work.height));
    Area {
        x: work.x + (work.width.max(0) - width) / 2,
        y: work.y + (work.height.max(0) - height) / 2,
        width,
        height,
    }
}

/// `remember`: the Appearance tick box. `saved_usable`: a saved place is
/// there and on a screen.
pub fn choose(remember: bool, saved_usable: bool) -> Place {
    if remember && saved_usable {
        Place::Saved
    } else {
        Place::Centered
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn area(x: i32, y: i32, width: i32, height: i32) -> Area {
        Area {
            x,
            y,
            width,
            height,
        }
    }

    #[test]
    fn centered_on_a_work_area_at_the_origin() {
        // 1024 x 768 with a 40 pixel taskbar at the bottom.
        assert_eq!(centered(area(0, 0, 1024, 728)), area(205, 145, 614, 437));
    }

    #[test]
    fn centered_on_a_work_area_away_from_the_origin() {
        // A screen left of the primary one, taskbar at the top.
        assert_eq!(
            centered(area(-1920, 40, 1920, 1040)),
            area(-1536, 248, 1152, 624)
        );
        // Taskbar on the left.
        assert_eq!(centered(area(48, 0, 976, 768)), area(243, 153, 586, 461));
    }

    #[test]
    fn centered_with_odd_pixel_counts() {
        assert_eq!(centered(area(0, 0, 1001, 701)), area(200, 140, 601, 421));
    }

    #[test]
    fn centered_leaves_a_fifth_on_each_side() {
        let work = area(0, 0, 2560, 1400);
        let c = centered(work);
        assert_eq!(c.x, 512);
        assert_eq!(work.width - c.x - c.width, 512);
        assert_eq!(c.y, 280);
        assert_eq!(work.height - c.y - c.height, 280);
    }

    #[test]
    fn centered_on_an_empty_work_area() {
        assert_eq!(centered(area(10, 20, 0, -5)), area(10, 20, 0, 0));
    }

    #[test]
    fn the_saved_place_only_when_remembered_and_usable() {
        assert_eq!(choose(true, true), Place::Saved);
        assert_eq!(choose(true, false), Place::Centered);
        assert_eq!(choose(false, true), Place::Centered);
        assert_eq!(choose(false, false), Place::Centered);
    }
}
