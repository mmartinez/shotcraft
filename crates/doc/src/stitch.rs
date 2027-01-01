//! Joins successive frames of a scrolling region into one tall image.
//!
//! Each row is hashed in cells, and each frame is matched against the previous one: the scroll
//! offset is the shift that makes the most rows line up. Cells that stay put in both frames
//! (sticky headers and footers, sidebars) say nothing about it, and columns at the sides with
//! little of their own (a scroll bar) are left out. A sticky header is kept once from the first
//! frame and the footer once from the last.

use std::ops::Range;

use image::RgbaImage;

/// Of the rows that are compared, as many percent may differ, because of what moves on its own.
const MAX_DIFFERENT: usize = 15;
const MIN_COMPARED_ROWS: usize = 6;
/// Cells per row at most, and the least width of one in pixels.
const MAX_CELLS: usize = 32;
const MIN_CELL_WIDTH: usize = 8;
/// The bit of a cell's hash that says the cell is empty: it has a single colour, and so does the one above it.
const PLAIN: u64 = 1;

#[derive(Debug, PartialEq, Eq)]
pub enum Push {
    /// `n` new rows were appended.
    Appended(usize),
    /// The frame shows nothing new (not scrolled yet, scrolled back a little, or the end was reached).
    Unchanged,
    /// No reliable offset; the frame was ignored.
    NoMatch,
}

pub struct Stitcher {
    width: u32,
    height: u32,
    /// Output rows so far (RGBA), excluding the sticky footer.
    out: Vec<u8>,
    last: Option<Frame>,
    footer: Option<usize>,
    max_height: u32,
}

struct Frame {
    img: RgbaImage,
    /// Cell hashes, `cells_per_row` for each row.
    cells: Vec<u64>,
    cells_per_row: usize,
}

impl Frame {
    fn new(img: RgbaImage) -> Self {
        let width = img.width() as usize;
        let cell_width = width.div_ceil(MAX_CELLS).max(MIN_CELL_WIDTH);
        let cells_per_row = width.div_ceil(cell_width);
        let mut cells = Vec::with_capacity(img.height() as usize * cells_per_row);
        let mut above = [0; MAX_CELLS];
        for row in img.as_raw().chunks_exact(width * 4) {
            for (cell, above) in row.chunks(cell_width * 4).zip(&mut above) {
                let pixels = cell.as_chunks::<4>().0;
                let hash = pixels.iter().fold(0u64, |h, &p| (h.rotate_left(5) ^ u32::from_ne_bytes(p) as u64).wrapping_mul(0x517c_c1b7_2722_0a95)) & !PLAIN;
                let plain = hash == *above && pixels.iter().all(|p| Some(p) == pixels.first());
                cells.push(if plain { hash | PLAIN } else { hash });
                *above = hash;
            }
        }
        Self { img, cells, cells_per_row }
    }

    fn rows(&self) -> std::slice::ChunksExact<'_, u64> {
        self.cells.chunks_exact(self.cells_per_row)
    }
}

impl Stitcher {
    pub fn new(max_height: u32) -> Self {
        Self { width: 0, height: 0, out: Vec::new(), last: None, footer: None, max_height }
    }

    pub fn height(&self) -> u32 {
        let footer = self.footer.unwrap_or(0) as u32;
        (self.out.len() / (self.width.max(1) as usize * 4)) as u32 + footer
    }

    pub fn is_full(&self) -> bool {
        self.height() >= self.max_height
    }

    pub fn push(&mut self, img: RgbaImage) -> Push {
        // A display that shrank mid-capture can crop to nothing; there are no rows to match.
        if img.width() == 0 || img.height() == 0 {
            return Push::NoMatch;
        }
        let frame = Frame::new(img);
        let Some(prev) = &self.last else {
            self.width = frame.img.width();
            self.height = frame.img.height();
            self.out = frame.img.as_raw().clone();
            self.last = Some(frame);
            return Push::Appended(self.height as usize);
        };
        if frame.img.dimensions() != (self.width, self.height) {
            return Push::NoMatch;
        }
        if frame.cells == prev.cells {
            return Push::Unchanged;
        }
        let h = self.height as usize;
        let row = self.width as usize * 4;
        let (columns, still) = compare_in_place(prev, &frame);
        if still {
            // Only something small changed, like a blinking caret or a line in a list. Empty rows do not count here,
            // so a few lines that scroll in an empty area are not small.
            return Push::Unchanged;
        }
        let find = |prev: &Frame, cur: &Frame, columns: &Range<usize>| {
            let same = |(p, c): &(&[u64], &[u64])| in_columns(p, columns).iter().zip(in_columns(c, columns)).all(|(p, c)| same_cell(*p, *c));
            let footer = self.footer.unwrap_or_else(|| prev.rows().zip(cur.rows()).rev().take(h / 3).take_while(same).count());
            find_offset(prev, cur, columns, h - footer).map(|(dy, clear)| (dy, clear, footer))
        };
        // The outermost column can hold the edge of a scroll bar next to content. Then the rows only match without it.
        let choices = [columns.clone(), columns.start + 1..columns.end, columns.start..columns.end - 1];
        let clear = |prev, cur| choices.iter().filter_map(|c| find(prev, cur, c)).find(|&(_, clear, _)| clear);
        // Where the rows repeat no distance is clear. Then the best one counts, if at least half of the area overlaps.
        let best = || find(prev, &frame, &columns).filter(|&(dy, ..)| at_least_half(h - dy, h));
        let Some((dy, _, footer)) = clear(prev, &frame).or_else(best) else {
            return if clear(&frame, prev).is_some() { Push::Unchanged } else { Push::NoMatch };
        };
        if self.footer.is_none() {
            // First match: the first frame was appended whole, but its footer belongs at the very end.
            self.footer = Some(footer);
            self.out.truncate((h - footer) * row);
        }
        let room = (self.max_height as usize).saturating_sub(self.height() as usize);
        let take = dy.min(room);
        let start = h - footer - dy;
        self.out.extend_from_slice(&frame.img.as_raw()[start * row..(start + take) * row]);
        self.last = Some(frame);
        Push::Appended(take)
    }

    /// The most recent `rows` stitched rows, for a live preview.
    pub fn tail(&self, rows: u32) -> Option<RgbaImage> {
        let row = self.width as usize * 4;
        let total = self.out.len() / row.max(1);
        let n = (rows as usize).min(total);
        if n == 0 {
            return None;
        }
        RgbaImage::from_raw(self.width, n as u32, self.out[(total - n) * row..].to_vec())
    }

    /// The stitched image, with the latest footer re-attached.
    pub fn finish(self) -> Option<RgbaImage> {
        let last = self.last?;
        let mut out = self.out;
        let row = self.width as usize * 4;
        let h = self.height as usize;
        if let Some(footer) = self.footer {
            out.extend_from_slice(&last.img.as_raw()[(h - footer) * row..h * row]);
        }
        let rows = (out.len() / row) as u32;
        RgbaImage::from_raw(self.width, rows, out)
    }
}

/// The columns of cells to match by, and whether nearly everything stayed where it was.
/// Columns at the sides where less than half as much changed as in the busiest one are left out:
/// a scroll bar changes only at the ends of its handle.
fn compare_in_place(prev: &Frame, cur: &Frame) -> (Range<usize>, bool) {
    let mut changed = [0usize; MAX_CELLS];
    let (mut rows, mut changed_rows) = (0usize, 0usize);
    for (p, c) in prev.rows().zip(cur.rows()) {
        let (mut any, mut any_changed) = (false, false);
        for ((p, c), changed) in p.iter().zip(c).zip(&mut changed) {
            if p & c & PLAIN == 0 {
                any = true;
                any_changed |= !same_cell(*p, *c);
                *changed += usize::from(!same_cell(*p, *c));
            }
        }
        rows += usize::from(any);
        changed_rows += usize::from(any_changed);
    }
    let still = !too_different(changed_rows, rows);
    let changed = changed.iter().take(cur.cells_per_row);
    let most = changed.clone().max().copied().unwrap_or(0);
    let busy = |&n: &usize| at_least_half(n, most);
    (changed.clone().position(busy).unwrap_or(0)..changed.clone().rposition(busy).map_or(0, |i| i + 1), still)
}

fn in_columns<'a>(row: &'a [u64], columns: &Range<usize>) -> &'a [u64] {
    row.get(columns.clone()).unwrap_or_default()
}

fn too_different(different: usize, rows: usize) -> bool {
    different * 100 > rows * MAX_DIFFERENT
}

fn at_least_half(n: usize, of: usize) -> bool {
    (of / 2..).contains(&n)
}

/// Scroll distance `dy` such that `prev` row `k + dy` equals `cur` row `k` above `band_end`, where a sticky footer starts.
/// The distance with the largest share of matching rows wins, unless it rests on far fewer rows than another.
/// The flag says that no other distance fits half as many rows about as well, or as many rows at all.
fn find_offset(prev: &Frame, cur: &Frame, columns: &Range<usize>, band_end: usize) -> Option<(usize, bool)> {
    // In a high area a short overlap can look alike by chance.
    let least = MIN_COMPARED_ROWS.max(band_end / 16);
    let mut found: Vec<(usize, f32, usize)> = Vec::new();
    let mut best: Option<(usize, f32, usize)> = None;
    for dy in 1..=band_end.saturating_sub(least) {
        let rows = band_end - dy;
        let mut compared = 0usize;
        let mut different = 0usize;
        for ((c, below), p) in cur.rows().zip(prev.rows().skip(dy)).zip(prev.rows()).take(rows) {
            let Some(same) = same_row(in_columns(c, columns), in_columns(below, columns), in_columns(p, columns)) else { continue };
            compared += 1;
            different += usize::from(!same);
            if too_different(different, rows) {
                break;
            }
        }
        if compared < MIN_COMPARED_ROWS || too_different(different, compared) {
            continue;
        }
        let matched = compared - different;
        let score = matched as f32 / compared as f32;
        found.push((dy, score, matched));
        if best.is_none_or(|(_, s, rows)| score > s && at_least_half(matched, rows)) {
            best = found.last().copied();
        }
    }
    let (dy, score, rows) = best?;
    let close = score - 0.05..;
    let rival = |&(d, s, r): &(usize, f32, usize)| d != dy && (close.contains(&s) && at_least_half(r, rows) || (rows..).contains(&r));
    Some((dy, !found.iter().any(rival)))
}

/// Whether two cells look the same, whatever is above them.
fn same_cell(a: u64, b: u64) -> bool {
    a | PLAIN == b | PLAIN
}

/// Whether row `cur` is the row `below` of the previous frame, or `None` when no cell can tell:
/// cells that did not change `in_place` and empty ones are skipped.
fn same_row(cur: &[u64], below: &[u64], in_place: &[u64]) -> Option<bool> {
    let mut same = None;
    for ((&c, &b), &p) in cur.iter().zip(below).zip(in_place) {
        if same_cell(c, p) || c & b & PLAIN != 0 {
            continue;
        }
        if !same_cell(c, b) {
            return Some(false);
        }
        same = Some(true);
    }
    same
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A tall page whose every row is distinct noise.
    fn page(w: u32, h: u32) -> RgbaImage {
        let mut state = 0x1234_5678u32;
        RgbaImage::from_fn(w, h, |_, _| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            let b = state.to_le_bytes();
            image::Rgba([b[0], b[1], b[2], 255])
        })
    }

    fn view(page: &RgbaImage, top: u32, h: u32) -> RgbaImage {
        image::imageops::crop_imm(page, 0, top, page.width(), h).to_image()
    }

    #[test]
    fn stitches_plain_scroll_exactly() {
        let p = page(16, 300);
        let mut s = Stitcher::new(10_000);
        for top in [0, 37, 80, 150, 200] {
            assert!(matches!(s.push(view(&p, top, 100)), Push::Appended(_)));
        }
        assert_eq!(s.push(view(&p, 200, 100)), Push::Unchanged);
        assert_eq!(s.finish().unwrap(), p);
    }

    #[test]
    fn keeps_sticky_header_and_footer_once() {
        let p = page(12, 400);
        let header = page(12, 10);
        let footer = view(&page(12, 50), 30, 15);
        let frame = |top: u32| {
            let mut f = view(&p, top, 120);
            image::imageops::replace(&mut f, &header, 0, 0);
            image::imageops::replace(&mut f, &footer, 0, 105);
            f
        };
        let mut s = Stitcher::new(10_000);
        for top in [0, 40, 95, 160] {
            s.push(frame(top));
        }
        let out = s.finish().unwrap();
        // header(10) + page rows 10..(160+105) + footer(15)
        assert_eq!(out.height(), 10 + (160 + 105 - 10) + 15);
        assert_eq!(view(&out, 0, 10), header);
        assert_eq!(view(&out, 10, 255), view(&p, 10, 255));
        assert_eq!(view(&out, out.height() - 15, 15), footer);
    }

    /// A page with lines of text: white space between them, ragged at the right.
    fn text_page(h: u32) -> RgbaImage {
        let noise = page(330, h);
        RgbaImage::from_fn(330, h, |x, y| {
            let ink = y % 24 < 14 && (20..260 + y / 24 * 37 % 100).contains(&x) && noise.get_pixel(x, y)[0] < 90;
            image::Rgba(if ink { [40, 40, 40, 255] } else { [255; 4] })
        })
    }

    const BAR: u32 = 14;

    /// What an area `h` high shows of `p` at `top`, with a scroll bar over the columns from `bar_x`.
    fn view_with_bar(p: &RgbaImage, top: u32, h: u32, bar_x: u32) -> RgbaImage {
        let mut f = view(p, top, h);
        let len = h * h / p.height();
        let start = top * (h - len) / (p.height() - h);
        for (y, x) in (0..h).flat_map(|y| (bar_x..bar_x + BAR).map(move |x| (y, x))) {
            let grey = if (start..start + len).contains(&y) { 130 } else { 240 };
            f.put_pixel(x, y, image::Rgba([grey, grey, grey, 255]));
        }
        f
    }

    /// The columns without the scroll bar.
    fn content(img: &RgbaImage) -> RgbaImage {
        image::imageops::crop_imm(img, BAR, 0, img.width() - 2 * BAR, img.height()).to_image()
    }

    #[test]
    fn scroll_bar_on_either_side_does_not_matter() {
        for (total, step) in [(700, 90), (1200, 60), (1200, 120), (1200, 300), (4000, 130), (4000, 300)] {
            let p = text_page(total);
            for bar_x in [0, p.width() - BAR] {
                let mut s = Stitcher::new(10_000);
                for top in (0..total - 400).step_by(step).chain([total - 400]) {
                    let pushed = s.push(view_with_bar(&p, top, 400, bar_x));
                    assert!(matches!(pushed, Push::Appended(_)), "{total} px page, steps of {step}, bar at {bar_x}, at {top}: {pushed:?}");
                }
                assert!(content(&s.finish().unwrap()) == content(&p), "{total} px page, steps of {step}, bar at {bar_x}");
            }
        }
    }

    #[test]
    fn sticky_header_and_footer_next_to_a_scroll_bar() {
        let p = text_page(1500);
        let bar_x = p.width() - BAR;
        let (header, footer) = (page(bar_x, 30), view(&page(bar_x, 60), 35, 25));
        let mut s = Stitcher::new(10_000);
        for top in (0..=1100).step_by(110) {
            let mut f = view_with_bar(&p, top, 400, bar_x);
            image::imageops::replace(&mut f, &header, 0, 0);
            image::imageops::replace(&mut f, &footer, 0, 375);
            assert!(matches!(s.push(f), Push::Appended(_)), "at {top}");
        }
        let mut whole = p;
        image::imageops::replace(&mut whole, &header, 0, 0);
        image::imageops::replace(&mut whole, &footer, 0, 1475);
        assert!(content(&s.finish().unwrap()) == content(&whole));
    }

    #[test]
    fn finds_the_track_again() {
        let p = text_page(3000);
        let frame = |top| view_with_bar(&p, top, 400, p.width() - BAR);
        let mut s = Stitcher::new(10_000);
        s.push(frame(0));
        assert_eq!(s.push(frame(150)), Push::Appended(150));
        for top in [700, 1100, 640] {
            assert_eq!(s.push(frame(top)), Push::NoMatch, "nothing in common at {top}");
        }
        assert_eq!(s.push(frame(60)), Push::Unchanged, "back on known content");
        assert_eq!(s.push(frame(330)), Push::Appended(180));
        assert!(content(&s.finish().unwrap()) == content(&view(&p, 0, 730)));
    }

    #[test]
    fn scrolling_back_a_little_is_not_a_lost_track() {
        for p in [page(16, 300), page(330, 300)] {
            let mut s = Stitcher::new(10_000);
            for (top, pushed) in [(0, Push::Appended(100)), (60, Push::Appended(60)), (25, Push::Unchanged), (90, Push::Appended(30))] {
                assert_eq!(s.push(view(&p, top, 100)), pushed, "{} px wide, at {top}", p.width());
            }
            assert_eq!(s.finish().unwrap(), view(&p, 0, 190));
        }
    }

    /// Empty space at the bottom of the first frames looks like a footer, which must leave enough rows to match by.
    #[test]
    fn empty_space_does_not_become_a_tall_footer() {
        let mut p = page(40, 250);
        for (y, x) in (60..125).flat_map(|y| (0..40).map(move |x| (y, x))) {
            p.put_pixel(x, y, image::Rgba([255; 4]));
        }
        let mut s = Stitcher::new(10_000);
        for top in [0, 5, 53, 93, 130] {
            assert!(matches!(s.push(view(&p, top, 120)), Push::Appended(_)), "at {top}");
        }
        assert_eq!(s.finish().unwrap(), p);
    }

    /// A frame 8 px wide with a row for each number; equal numbers give equal rows and 0 an empty one.
    fn frame_of(rows: &[u32]) -> Frame {
        Frame::new(RgbaImage::from_fn(8, rows.len() as u32, |x, y| {
            let id = rows[y as usize];
            image::Rgba(if id > 0 && x == 3 { [id as u8, (id >> 8) as u8, 0, 255] } else { [255; 4] })
        }))
    }

    fn offset_of(prev: &[u32], cur: &[u32]) -> Option<(usize, bool)> {
        find_offset(&frame_of(prev), &frame_of(cur), &(0..1), prev.len())
    }

    #[test]
    fn how_many_rows_may_differ() {
        assert!(!too_different(3, 20) && too_different(4, 20) && !too_different(0, 0));
    }

    #[test]
    fn the_least_that_counts_as_a_match() {
        // The first empty row below others counts as well.
        let prev: Vec<u32> = (1..=11).chain([0; 2]).collect();
        let cur: Vec<u32> = (7..=11).chain([0; 8]).collect();
        assert_eq!(offset_of(&prev, &cur), Some((6, true)), "six rows");
        let prev: Vec<u32> = (1..=10).chain([0; 3]).collect();
        let cur: Vec<u32> = (7..=10).chain([0; 9]).collect();
        assert_eq!(offset_of(&prev, &cur), None, "five rows");

        let prev: Vec<u32> = (1..=30).collect();
        let mut cur: Vec<u32> = (11..=30).chain([0; 10]).collect();
        cur[4..7].copy_from_slice(&[104, 105, 106]);
        assert_eq!(offset_of(&prev, &cur), Some((10, true)), "17 of 20 rows");
        cur[7] = 107;
        assert_eq!(offset_of(&prev, &cur), None, "16 of 20 rows");
    }

    #[test]
    fn a_short_perfect_match_does_not_beat_a_long_one() {
        let prev: Vec<u32> = (1..=90).chain(11..=20).collect();
        let mut cur: Vec<u32> = prev[10..].iter().copied().chain(200..210).collect();
        cur[40] = 199;
        assert_eq!(offset_of(&prev, &cur), Some((10, true)));
    }

    #[test]
    fn repeating_rows_match_where_the_different_one_fits() {
        let page: Vec<u32> = (0..135).map(|i| if i == 25 { 99 } else { i % 20 + 1 }).collect();
        assert_eq!(offset_of(&page[..100], &page[35..]), Some((35, false)));
    }

    #[test]
    fn a_worse_match_does_not_cast_doubt_on_an_exact_one() {
        let page: Vec<u32> = (0..165).map(|y| if (65..96).contains(&y) { 200 + y % 5 } else { y + 1 }).collect();
        assert_eq!(offset_of(&page[..100], &page[65..]), Some((65, true)), "70 fits 26 of 30 rows");
    }

    #[test]
    fn the_shortest_overlap_in_a_high_area() {
        let p = page(40, 800);
        let pushed = |top| {
            let mut s = Stitcher::new(10_000);
            s.push(view(&p, 0, 400));
            s.push(view(&p, top, 400))
        };
        assert_eq!(pushed(375), Push::Appended(375));
        assert_eq!(pushed(376), Push::NoMatch);
    }

    #[test]
    fn one_column_that_repeats_does_not_outvote_the_others() {
        let noise = page(16, 300);
        let p = RgbaImage::from_fn(16, 300, |x, y| *noise.get_pixel(x, if x < 8 { y % 60 } else { y }));
        let mut s = Stitcher::new(10_000);
        s.push(view(&p, 0, 100));
        assert_eq!(s.push(view(&p, 70, 100)), Push::Appended(70));
    }

    #[test]
    fn colour_gradients_scroll() {
        let p = RgbaImage::from_fn(16, 250, |x, y| image::Rgba(if x < 8 { [y as u8, 0, 0, 255] } else { [0, 0, y as u8, 255] }));
        let mut s = Stitcher::new(10_000);
        for top in [0, 30, 90, 150] {
            assert!(matches!(s.push(view(&p, top, 100)), Push::Appended(_)), "at {top}");
        }
        assert_eq!(s.finish().unwrap(), p);
    }

    #[test]
    fn a_footer_is_whole_when_the_content_above_it_has_its_colour() {
        let grey = image::Rgba([90, 90, 90, 255]);
        let mut p = page(40, 300);
        for x in 0..40 {
            p.put_pixel(x, 89, grey);
        }
        let footer = RgbaImage::from_pixel(40, 30, grey);
        let mut s = Stitcher::new(10_000);
        for top in [0, 20, 60] {
            let mut f = view(&p, top, 100);
            image::imageops::replace(&mut f, &footer, 0, 70);
            assert!(matches!(s.push(f), Push::Appended(_)), "at {top}");
        }
        let mut whole = view(&p, 0, 160);
        image::imageops::replace(&mut whole, &footer, 0, 130);
        assert!(s.finish().unwrap() == whole);
    }

    #[test]
    fn a_few_lines_on_an_empty_page_are_enough() {
        let noise = page(40, 560);
        let p = RgbaImage::from_fn(40, 560, |x, y| if (190..200).contains(&y) { *noise.get_pixel(x, y) } else { image::Rgba([255; 4]) });
        let mut s = Stitcher::new(10_000);
        s.push(view(&p, 0, 400));
        for top in [40, 80, 120, 160] {
            assert_eq!(s.push(view(&p, top, 400)), Push::Appended(40), "at {top}");
        }
        assert!(s.finish().unwrap() == p);
    }

    #[test]
    fn rows_that_repeat_are_not_added_twice() {
        let noise = page(40, 200);
        // Rows repeat every 20 but for 40 to 54, and three change while the content scrolls by 55.
        let p = RgbaImage::from_fn(40, 155, |x, y| *noise.get_pixel(x, if (40..55).contains(&y) { y } else { y % 20 }));
        let mut scrolled = view(&p, 55, 100);
        for y in [30, 35, 40] {
            image::imageops::replace(&mut scrolled, &view(&noise, 150 + y, 1), 0, y as i64);
        }
        let mut s = Stitcher::new(10_000);
        s.push(view(&p, 0, 100));
        assert!(!matches!(s.push(scrolled), Push::Appended(_)), "75 fits as well, and would add 20 rows twice");
        assert_eq!(s.push(view(&p, 30, 100)), Push::Appended(30));
    }

    #[test]
    fn repeating_rows_need_half_of_the_area_to_match() {
        let noise = page(40, 300);
        // Rows 70 to 99 repeat every 10.
        let p = RgbaImage::from_fn(40, 300, |x, y| *noise.get_pixel(x, if (70..100).contains(&y) { 70 + y % 10 } else { y }));
        let mut s = Stitcher::new(10_000);
        s.push(view(&p, 0, 100));
        assert_eq!(s.push(view(&p, 70, 100)), Push::NoMatch, "70, 80 or 90");

        let repeating = RgbaImage::from_fn(40, 300, |x, y| *p.get_pixel(x, 70 + y % 10));
        let mut s = Stitcher::new(10_000);
        s.push(view(&repeating, 0, 100));
        assert_eq!(s.push(view(&repeating, 5, 100)), Push::Appended(5));
    }

    #[test]
    fn scroll_bar_next_to_a_border_with_all_content_on_the_other_side() {
        for (bar_x, border, text) in [(316, 308..316, 20..100), (0, 14..22, 200..280)] {
            let noise = page(330, 1000);
            let p = RgbaImage::from_fn(330, 1000, |x, y| {
                if border.contains(&x) || text.contains(&x) && y % 24 < 14 { *noise.get_pixel(x, y) } else { image::Rgba([255; 4]) }
            });
            let mut s = Stitcher::new(10_000);
            for top in [0, 120, 240, 360, 480, 600] {
                assert!(matches!(s.push(view_with_bar(&p, top, 400, bar_x)), Push::Appended(_)), "bar at {bar_x}, at {top}");
            }
            assert!(content(&s.finish().unwrap()) == content(&p), "bar at {bar_x}");
        }
    }

    #[test]
    fn scrolling_up_first_over_a_sticky_footer() {
        let p = page(40, 300);
        let footer = view(&page(40, 100), 70, 30);
        let frame = |top| {
            let mut f = view(&p, top, 100);
            image::imageops::replace(&mut f, &footer, 0, 70);
            f
        };
        let mut s = Stitcher::new(10_000);
        s.push(frame(50));
        assert_eq!(s.push(frame(30)), Push::Unchanged);
        assert_eq!(s.push(frame(70)), Push::Appended(20));
    }

    #[test]
    fn rows_that_look_like_the_ones_above_them_count() {
        let p = page(40, 15);
        let bands = RgbaImage::from_fn(40, 300, |x, y| *p.get_pixel(x, y / 20));
        let mut s = Stitcher::new(10_000);
        for top in (0..=200).step_by(5) {
            assert!(matches!(s.push(view(&bands, top, 100)), Push::Appended(_)), "at {top}");
        }
        assert_eq!(s.finish().unwrap(), bands);
    }

    #[test]
    fn a_list_that_updates_does_not_scroll() {
        let list = page(40, 100);
        let mut s = Stitcher::new(10_000);
        s.push(list.clone());
        let mut updated = list.clone();
        image::imageops::replace(&mut updated, &view(&list, 50, 6), 0, 40);
        assert_eq!(s.push(updated), Push::Unchanged);
    }

    #[test]
    fn a_blinking_caret_is_not_a_lost_track() {
        let p = text_page(400);
        let mut s = Stitcher::new(10_000);
        s.push(p.clone());
        let mut caret = p;
        for y in 100..118 {
            caret.put_pixel(150, y, image::Rgba([0, 0, 0, 255]));
        }
        assert_eq!(s.push(caret), Push::Unchanged);
    }

    #[test]
    fn ignores_unrelated_frame() {
        let mut s = Stitcher::new(10_000);
        s.push(page(8, 60));
        let other = RgbaImage::from_fn(8, 60, |x, y| image::Rgba([(x * 31) as u8, (y * 7) as u8, 99, 255]));
        assert_eq!(s.push(other), Push::NoMatch);
    }

    #[test]
    fn stops_at_max_height() {
        let p = page(8, 400);
        let mut s = Stitcher::new(150);
        s.push(view(&p, 0, 100));
        s.push(view(&p, 90, 100));
        assert!(s.is_full());
        assert_eq!(s.finish().unwrap().height(), 150);
    }

    #[test]
    fn empty_frames_are_skipped() {
        let p = page(8, 200);
        let mut s = Stitcher::new(10_000);
        assert_eq!(s.push(RgbaImage::new(0, 100)), Push::NoMatch, "nothing to start from");
        s.push(view(&p, 0, 100));
        assert_eq!(s.push(RgbaImage::new(0, 100)), Push::NoMatch);
        assert!(matches!(s.push(view(&p, 40, 100)), Push::Appended(40)));
    }
}
