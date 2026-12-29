//! Where the preview pane stands in a text: only what is in view is laid
//! out, so the height of the rest is not known and not needed.

/// The top of the view: a place in one of the items, which are a text's
/// parts or a Markdown file's blocks.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Place {
    pub item: usize,
    /// Below the item's top, in points.
    pub y: f32,
    /// Set by the scroll bar: how far down the item, of 1, once its height
    /// is known.
    share: Option<f32>,
}

impl Place {
    /// So far below the top of an item, or above it.
    pub fn to(item: usize, y: f32) -> Self {
        Self {
            item,
            y,
            share: None,
        }
    }

    /// `whole`: 0 the top of the first item, 1 the end of the last.
    pub fn at(whole: f32, count: usize) -> Self {
        let place = f64::from(whole.clamp(0.0, 1.0)) * count as f64;
        let item = (place as usize).min(count.saturating_sub(1));
        Self {
            item,
            y: 0.0,
            share: Some((place - item as f64) as f32),
        }
    }

    /// Down by this much, or up.
    pub fn move_by(&mut self, points: f32) {
        self.y += points;
    }

    /// Puts it into the item it is in, and no lower than the end allows.
    /// `height` is an item's, `None` while it is not loaded.
    pub fn settle(
        &mut self,
        count: usize,
        view: f32,
        height: &mut dyn FnMut(usize) -> Option<f32>,
    ) {
        if count == 0 {
            *self = Self::default();
            return;
        }
        self.item = self.item.min(count - 1);
        if let Some(share) = self.share
            && let Some(high) = height(self.item)
        {
            self.y += share * high;
            self.share = None;
        }
        self.up(height);
        while self.item + 1 < count
            && let Some(high) = height(self.item)
            && self.y >= high
        {
            self.y -= high;
            self.item += 1;
        }
        // What there is below the top of the view, up to its height.
        let mut below = -self.y;
        for item in self.item..count {
            if below >= view {
                return;
            }
            let Some(high) = height(item) else { return };
            below += high;
        }
        if below < view {
            self.y -= view - below;
            self.up(height);
        }
    }

    fn up(&mut self, height: &mut dyn FnMut(usize) -> Option<f32>) {
        while self.y < 0.0 {
            match self.item.checked_sub(1).and_then(|i| Some((i, height(i)?))) {
                Some((item, high)) => {
                    self.item = item;
                    self.y += high;
                }
                None => self.y = 0.0,
            }
        }
    }

    /// Where the view begins and ends in the whole, each of 1.
    pub fn span(
        &self,
        count: usize,
        view: f32,
        height: &mut dyn FnMut(usize) -> Option<f32>,
    ) -> (f32, f32) {
        let mut high = |item: usize| height(item).unwrap_or(view).max(1.0);
        let share = |item: usize, y: f32, high: f32| {
            ((item as f64 + f64::from((y / high).clamp(0.0, 1.0))) / count.max(1) as f64) as f32
        };
        let from = share(self.item, self.y, high(self.item));
        let (mut item, mut y) = (self.item, self.y + view);
        while item + 1 < count && y >= high(item) {
            y -= high(item);
            item += 1;
        }
        (from, share(item, y, high(item)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settled(mut place: Place, heights: &[Option<f32>], view: f32) -> (usize, f32) {
        place.settle(heights.len(), view, &mut |i| heights[i]);
        (place.item, place.y)
    }

    fn place(item: usize, y: f32) -> Place {
        Place {
            item,
            y,
            share: None,
        }
    }

    const ALL: [Option<f32>; 4] = [Some(100.0), Some(50.0), Some(200.0), Some(30.0)];

    #[test]
    fn the_place_goes_from_item_to_item() {
        assert_eq!(settled(place(0, 120.0), &ALL, 60.0), (1, 20.0));
        assert_eq!(settled(place(0, 160.0), &ALL, 60.0), (2, 10.0));
        assert_eq!(settled(place(2, -60.0), &ALL, 60.0), (0, 90.0));
    }

    #[test]
    fn it_stops_at_the_top_and_at_the_end() {
        assert_eq!(settled(place(1, -900.0), &ALL, 60.0), (0, 0.0));
        assert_eq!(settled(place(3, 900.0), &ALL, 60.0), (2, 170.0));
        // All of it fits.
        assert_eq!(settled(place(3, 0.0), &ALL, 900.0), (0, 0.0));
        assert_eq!(settled(place(5, 7.0), &[], 60.0), (0, 0.0));
    }

    #[test]
    fn it_waits_where_an_item_is_not_loaded() {
        let some = [Some(100.0), None, Some(200.0), None];
        assert_eq!(settled(place(2, -10.0), &some, 60.0), (2, 0.0));
        assert_eq!(settled(place(0, 130.0), &some, 60.0), (1, 30.0));
        assert_eq!(settled(place(3, 0.0), &some, 60.0), (3, 0.0));
    }

    #[test]
    fn the_scroll_bar_leads_to_its_share_of_the_whole() {
        let mut at = Place::at(0.625, 4);
        at.settle(4, 60.0, &mut |_| None);
        assert_eq!((at.item, at.y), (2, 0.0));
        at.settle(4, 60.0, &mut |i| ALL[i]);
        assert_eq!((at.item, at.y), (2, 100.0));
        assert_eq!(settled(Place::at(1.0, 4), &ALL, 60.0), (2, 170.0));
        let span = place(0, 50.0).span(4, 75.0, &mut |i| ALL[i]);
        assert_eq!(span, (0.125, 0.375));
        assert_eq!(place(0, 0.0).span(4, 900.0, &mut |i| ALL[i]), (0.0, 1.0));
    }
}
