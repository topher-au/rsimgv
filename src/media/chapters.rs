//! A video's chapters: where each starts, and the questions the controls ask of them, such as which one a position
//! is in, where a click on the position bar snaps to, and where the previous or next chapter begins.

/// Microseconds in a second, the unit that media timestamps use.
const MICROS: i64 = 1_000_000;
/// How far into a chapter a "previous chapter" request goes back to the start of the same chapter, rather than the one
/// before it, as a player's previous-chapter button does.
const RESTART_WITHIN: i64 = 3 * MICROS;
/// How far past a chapter's start the position may be for "next chapter" to still count that chapter as ahead.
const AHEAD_BY: i64 = MICROS / 20;

/// A chapter: where it starts, in microseconds, and its title, which may be empty.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Chapter {
    pub start: i64,
    pub title: String,
}

/// The index of the chapter `position` is in: the last that starts at or before it. `None` before the first one.
/// `chapters` are in order of start.
pub fn current(chapters: &[Chapter], position: i64) -> Option<usize> {
    chapters.iter().rposition(|chapter| chapter.start <= position)
}

/// Where the previous chapter's start is, from `position`. Within the first moments of a chapter that is the chapter
/// before; later in it, the start of the chapter itself. `None` when there is nothing earlier to go to.
pub fn previous_start(chapters: &[Chapter], position: i64) -> Option<i64> {
    let index = current(chapters, position)?;
    if position - chapters[index].start > RESTART_WITHIN || index == 0 {
        // The first chapter is restarted too, unless the position is already at its start.
        let start = chapters[index].start;
        return (start < position).then_some(start);
    }
    Some(chapters[index - 1].start)
}

/// Where the next chapter starts, from `position`. `None` in the last chapter.
pub fn next_start(chapters: &[Chapter], position: i64) -> Option<i64> {
    chapters.iter().map(|chapter| chapter.start).find(|start| *start > position.saturating_add(AHEAD_BY))
}

/// The start of the chapter within `tolerance` of `position`, nearest first, or `position` when none is.
pub fn snap(chapters: &[Chapter], position: i64, tolerance: i64) -> i64 {
    if tolerance < 0 {
        return position;
    }
    // Distances in i128: `start - position` in i64 overflows (and `abs` panics on MIN) for chapter
    // times at the extremes a corrupt file could hold.
    let distance = |start: i64| (i128::from(start) - i128::from(position)).unsigned_abs();
    chapters
        .iter()
        .map(|chapter| chapter.start)
        .filter(|start| distance(*start) <= u128::try_from(tolerance).unwrap_or(0))
        .min_by_key(|start| distance(*start))
        .unwrap_or(position)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chapters() -> Vec<Chapter> {
        [0, 60, 120].iter().map(|seconds| Chapter { start: seconds * MICROS, title: String::new() }).collect()
    }

    #[test]
    fn the_current_chapter_is_the_last_one_started() {
        let chapters = chapters();
        assert_eq!(current(&chapters, 0), Some(0));
        assert_eq!(current(&chapters, 59 * MICROS), Some(0));
        assert_eq!(current(&chapters, 60 * MICROS), Some(1));
        assert_eq!(current(&chapters, 500 * MICROS), Some(2));
        assert_eq!(current(&[], 0), None);
        let late = [Chapter { start: 10 * MICROS, title: String::new() }];
        assert_eq!(current(&late, 5 * MICROS), None);
    }

    #[test]
    fn previous_goes_to_this_chapters_start_unless_just_in() {
        let chapters = chapters();
        assert_eq!(previous_start(&chapters, 90 * MICROS), Some(60 * MICROS));
        assert_eq!(previous_start(&chapters, 61 * MICROS), Some(0));
        assert_eq!(previous_start(&chapters, 10 * MICROS), Some(0));
        assert_eq!(previous_start(&chapters, 0), None, "nothing before the start");
        assert_eq!(previous_start(&[], 10 * MICROS), None);
    }

    #[test]
    fn next_goes_to_the_chapter_ahead() {
        let chapters = chapters();
        assert_eq!(next_start(&chapters, 0), Some(60 * MICROS));
        assert_eq!(next_start(&chapters, 60 * MICROS), Some(120 * MICROS));
        assert_eq!(next_start(&chapters, 120 * MICROS), None, "nothing after the last");
        assert_eq!(next_start(&[], 0), None);
    }

    #[test]
    fn snapping_takes_the_nearest_chapter_within_reach() {
        let chapters = chapters();
        assert_eq!(snap(&chapters, 58 * MICROS, 3 * MICROS), 60 * MICROS);
        assert_eq!(snap(&chapters, 62 * MICROS, 1 * MICROS), 62 * MICROS);
        assert_eq!(snap(&chapters, 90 * MICROS, 3 * MICROS), 90 * MICROS);
    }
}
