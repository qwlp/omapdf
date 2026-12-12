//! Turn word rectangles into continuous line highlights without bridging columns.
use crate::document::Rect;

pub fn line_boxes(words: &[Rect]) -> Vec<Rect> {
    let mut words: Vec<_> = words
        .iter()
        .copied()
        .filter(|r| {
            r.x.is_finite()
                && r.y.is_finite()
                && r.width.is_finite()
                && r.height.is_finite()
                && r.width > 0.
                && r.height > 0.
        })
        .collect();
    words.sort_by(|a, b| a.y.total_cmp(&b.y).then(a.x.total_cmp(&b.x)));
    let mut lines: Vec<Rect> = vec![];
    let mut max_height = 0_f32;
    for word in words {
        if let Some(line) = lines
            .iter_mut()
            .rev()
            .take_while(|line| word.y <= line.y + max_height)
            .find(|line| {
                let overlap = (line.y + line.height).min(word.y + word.height) - line.y.max(word.y);
                let gap = (word.x - (line.x + line.width))
                    .max(line.x - (word.x + word.width))
                    .max(0.);
                overlap >= line.height.min(word.height) * 0.5
                    && gap <= line.height.max(word.height) * 1.8
            })
        {
            let right = (line.x + line.width).max(word.x + word.width);
            let bottom = (line.y + line.height).max(word.y + word.height);
            line.x = line.x.min(word.x);
            line.y = line.y.min(word.y);
            line.width = right - line.x;
            line.height = bottom - line.y;
            max_height = max_height.max(line.height);
        } else {
            max_height = max_height.max(word.height);
            lines.push(word);
        }
    }
    lines
}

/// Legacy uppercase types underline; `_` strikes through text.
pub fn decoration(kind: char, mut rect: Rect) -> Rect {
    if kind.is_ascii_uppercase() || kind == '_' {
        let thickness = (rect.height * 0.075).max(0.7);
        rect.y += if kind == '_' {
            rect.height * 0.5
        } else {
            rect.height - thickness
        };
        rect.height = thickness;
    }
    rect
}

#[derive(Default)]
pub struct OverlayCache {
    revision: Option<u64>,
    pages: std::collections::HashMap<usize, Saved>,
    transient: std::collections::HashMap<usize, Transient>,
}
#[derive(Default)]
struct Saved {
    lines: Vec<(char, Rect)>,
    words: std::collections::HashSet<[u32; 4]>,
}
fn key(r: Rect) -> [u32; 4] {
    [r.x, r.y, r.width, r.height].map(|n| if n == 0. { 0 } else { n.to_bits() })
}

#[derive(Default)]
struct Transient {
    selection: Option<std::ops::Range<usize>>,
    generation: u64,
    matches: usize,
    shown: bool,
    selected: Vec<Rect>,
    matched: Vec<Rect>,
}
impl OverlayCache {
    pub fn clear_transient(&mut self) {
        self.transient.clear();
    }
    pub fn update(
        &mut self,
        revision: u64,
        highlights: &[crate::state::Highlight],
        visible: &[crate::layout::PageBox],
    ) {
        if self.revision != Some(revision) {
            self.pages.clear();
            self.transient.clear();
            for h in highlights {
                let saved = self.pages.entry(h.page).or_default();
                saved.lines.extend(
                    line_boxes(&h.rects)
                        .into_iter()
                        .map(|r| (h.kind, decoration(h.kind, r))),
                );
                saved.words.extend(h.rects.iter().copied().map(key));
            }
            self.revision = Some(revision);
        }
        self.transient
            .retain(|page, _| visible.iter().any(|p| p.page == *page));
    }
    pub fn saved(&self, page: usize) -> &[(char, Rect)] {
        self.pages.get(&page).map_or(&[], |s| s.lines.as_slice())
    }
    pub fn transient(
        &mut self,
        page: usize,
        words: &[crate::document::Word],
        selection: Option<std::ops::Range<usize>>,
        matches: &[crate::search::Hit],
        generation: u64,
        shown: bool,
    ) -> (&[Rect], &[Rect]) {
        let entry = self.transient.entry(page).or_default();
        if entry.selection != selection
            || entry.generation != generation
            || entry.matches != matches.len()
            || entry.shown != shown
        {
            let saved = self.pages.get(&page).filter(|_| shown);
            let available = |rect: &Rect| saved.is_none_or(|s| !s.words.contains(&key(*rect)));
            let selected = selection
                .clone()
                .into_iter()
                .flatten()
                .map(|i| words[i].rect)
                .filter(available)
                .collect::<Vec<_>>();
            let mut matched = vec![];
            let mut next = 0;
            for &(_, start, end) in matches {
                for (i, word) in words.iter().enumerate().take(end).skip(start.max(next)) {
                    if !selection.as_ref().is_some_and(|r| r.contains(&i)) && available(&word.rect)
                    {
                        matched.push(word.rect);
                    }
                }
                next = next.max(end);
            }
            *entry = Transient {
                selection,
                generation,
                shown,
                matches: matches.len(),
                selected: line_boxes(&selected),
                matched: line_boxes(&matched),
            };
        }
        (&entry.selected, &entry.matched)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn fills_word_spaces_but_keeps_lines_and_columns_separate() {
        let word = |x, y, width| Rect {
            x,
            y,
            width,
            height: 10.,
        };
        let boxes = line_boxes(&[
            word(10., 10., 20.),
            word(35., 10., 25.),
            word(10., 24., 30.),
            word(200., 10., 30.),
        ]);
        assert_eq!(boxes.len(), 3);
        assert!(boxes.contains(&word(10., 10., 50.)));
        assert!(boxes.contains(&word(10., 24., 30.)));
        assert!(boxes.contains(&word(200., 10., 30.)));
        assert!(line_boxes(&[]).is_empty());
    }
}
