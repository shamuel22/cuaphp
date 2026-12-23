//! Searching a sequence within another in linear time.
//!
//! Scripts choose both sequences, so the obvious search, which costs their product, would let
//! two strings keep a worker busy for hours. The usual text is found by comparing at each place
//! where the first element occurs. Once that has cost more than a linear search would, the
//! two-way algorithm of Crochemore and Perrin takes over, which needs no memory.

use std::cmp::Ordering;

/// Position of the first occurrence of `needle`.
pub(crate) fn find<T: Ord + Copy>(hay: &[T], needle: &[T]) -> Option<usize> {
    let Some(first) = needle.first() else {
        return Some(0);
    };
    let last = hay.len().checked_sub(needle.len())?;
    let (mut at, mut cost) = (0, 0);
    while at <= last {
        at += hay[at..=last].iter().position(|x| x == first)?;
        if hay[at..].starts_with(needle) {
            return Some(at);
        }
        at += 1;
        cost += needle.len();
        if cost > 4096 + 4 * at {
            let (rest, size) = (&hay[at..], needle.len());
            return two_way(rest.len(), size, |i| rest[i], |i| needle[i]).map(|i| at + i);
        }
    }
    None
}

/// Position of the last occurrence of `needle`.
pub(crate) fn find_last<T: Ord + Copy>(hay: &[T], needle: &[T]) -> Option<usize> {
    let Some(end) = needle.last() else {
        return Some(hay.len());
    };
    let size = needle.len();
    let (mut to, mut cost) = (hay.len(), 0);
    while to >= size {
        to = size + hay[size - 1..to].iter().rposition(|x| x == end)?;
        if hay[..to].ends_with(needle) {
            return Some(to - size);
        }
        to -= 1;
        cost += size;
        if cost > 4096 + 4 * (hay.len() - to) {
            // The first occurrence when both are read backwards.
            let found = two_way(to, size, |i| hay[to - 1 - i], |i| needle[size - 1 - i]);
            return found.map(|i| to - i - size);
        }
    }
    None
}

/// Start and period of the greatest suffix in the given order of the elements.
fn greatest_suffix<T: Ord>(
    size: usize,
    needle: &impl Fn(usize) -> T,
    reverse: bool,
) -> (usize, usize) {
    let (mut left, mut right, mut offset, mut period) = (0, 1, 0, 1);
    while right + offset < size {
        let mut order = needle(right + offset).cmp(&needle(left + offset));
        if reverse {
            order = order.reverse();
        }
        match order {
            Ordering::Less => {
                right += offset + 1;
                offset = 0;
                period = right - left;
            }
            Ordering::Equal if offset + 1 == period => {
                right += period;
                offset = 0;
            }
            Ordering::Equal => offset += 1,
            Ordering::Greater => {
                left = right;
                right += 1;
                offset = 0;
                period = 1;
            }
        }
    }
    (left, period)
}

fn two_way<T: Ord + Copy>(
    len: usize,
    size: usize,
    hay: impl Fn(usize) -> T,
    needle: impl Fn(usize) -> T,
) -> Option<usize> {
    let (cut, period) =
        greatest_suffix(size, &needle, false).max(greatest_suffix(size, &needle, true));
    let periodic = cut + period <= size && (0..cut).all(|i| needle(i) == needle(period + i));
    let step = if periodic {
        period
    } else {
        cut.max(size - cut) + 1
    };
    // Elements at the start of the needle known to match, for a periodic one.
    let mut known = 0;
    let mut at = 0;
    while at + size <= len {
        if let Some(i) = (cut.max(known)..size).find(|&i| needle(i) != hay(at + i)) {
            at += i - cut + 1;
            known = 0;
        } else if (known..cut).rev().any(|i| needle(i) != hay(at + i)) {
            at += step;
            known = if periodic { size - period } else { 0 };
        } else {
            return Some(at);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every needle of up to 6 letters in every text of up to 9, over two letters.
    #[test]
    fn finds_what_the_obvious_search_finds() {
        let words = |longest: u32| {
            (0..=longest).flat_map(|n| {
                (0..1u32 << n).map(move |w| (0..n).map(|i| (w >> i & 1) as u8).collect::<Vec<_>>())
            })
        };
        let texts: Vec<_> = words(9).collect();
        for needle in words(6) {
            let size = needle.len();
            for text in &texts {
                let places: Vec<usize> = (0..=text.len())
                    .filter(|i| text[*i..].starts_with(&needle))
                    .collect();
                let (first, last) = (places.first().copied(), places.last().copied());
                assert_eq!(find(text, &needle), first, "{needle:?} in {text:?}");
                assert_eq!(find_last(text, &needle), last, "{needle:?} in {text:?}");
                if size > 0 {
                    let len = text.len();
                    let found = two_way(len, size, |i| text[i], |i| needle[i]);
                    assert_eq!(found, first, "{needle:?} in {text:?}");
                    let back = two_way(len, size, |i| text[len - 1 - i], |i| needle[size - 1 - i]);
                    let back = back.map(|i| len - i - size);
                    assert_eq!(back, last, "{needle:?} in {text:?}");
                }
            }
        }
    }

    /// The obvious search would need 10^11 comparisons for each of these.
    #[test]
    fn hostile_text_takes_linear_time() {
        const N: usize = 300_000;
        let text = vec![b'a'; 2 * N];
        let mut needle = vec![b'a'; N];
        needle[N - 1] = b'b';
        assert_eq!(find(&text, &needle), None);
        assert_eq!(find_last(&text, &needle), None);
        needle.rotate_right(1);
        assert_eq!(find(&text, &needle), None);
        assert_eq!(find_last(&text, &needle), None);
        needle.rotate_right(N / 2);
        let text = [&text[..], &needle, &text].concat();
        assert_eq!(find(&text, &needle), Some(2 * N));
        assert_eq!(find_last(&text, &needle), Some(2 * N));
    }
}
