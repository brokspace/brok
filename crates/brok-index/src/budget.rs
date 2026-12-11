//! Admission of files to a batch by their bytes (brokspace/brok#72).
//!
//! Indexing is one pipeline with one consumer: a batch is read and chunked
//! (in parallel), written, and only then is the next one read. So the bytes
//! in flight are the bytes of the batch being worked on, and the way to bound
//! them is to decide how many files that batch admits. No semaphore is needed
//! and none can deadlock: the reader never waits for the writer to free
//! something it has not yet been given.

/// How many of the first `items` make the next batch.
///
/// A batch ends at `max_items`, or just before the item that would take its
/// bytes past `budget` (`None`: no byte limit). The first item is always
/// admitted, so a single item larger than the whole budget goes through alone
/// instead of blocking everything behind it.
pub(crate) fn admit<T>(items: &[T], max_items: usize, budget: Option<u64>, cost: impl Fn(&T) -> u64) -> usize {
    let mut count = 0;
    let mut bytes = 0u64;
    for item in items.iter().take(max_items.max(1)) {
        let next = bytes.saturating_add(cost(item));
        if count > 0 && budget.is_some_and(|budget| next > budget) {
            break;
        }
        bytes = next;
        count += 1;
    }
    count
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sizes(items: &[u64], max_items: usize, budget: Option<u64>) -> usize {
        admit(items, max_items, budget, |&n| n)
    }

    #[test]
    fn without_a_budget_only_the_count_limits_a_batch() {
        assert_eq!(sizes(&[5; 10], 4, None), 4);
        assert_eq!(sizes(&[5; 3], 4, None), 3);
        assert_eq!(sizes(&[], 4, None), 0);
    }

    #[test]
    fn a_batch_stops_before_the_file_that_passes_the_budget() {
        assert_eq!(sizes(&[4, 4, 4], 10, Some(8)), 2);
        assert_eq!(sizes(&[4, 4, 4], 10, Some(12)), 3);
        assert_eq!(sizes(&[1, 1, 9], 10, Some(8)), 2);
    }

    #[test]
    fn a_file_larger_than_the_budget_goes_through_alone() {
        assert_eq!(sizes(&[100, 1, 1], 10, Some(8)), 1);
        // And the small ones before it do not wait for it.
        assert_eq!(sizes(&[1, 1, 100, 1], 10, Some(8)), 2);
        assert_eq!(sizes(&[100], 10, Some(0)), 1);
        assert_eq!(sizes(&[1, 1], 10, Some(0)), 1, "a zero budget is one file at a time");
    }

    #[test]
    fn a_batch_always_makes_progress() {
        // Whatever the limits, a non-empty list admits at least one item.
        assert_eq!(sizes(&[u64::MAX, u64::MAX], 0, Some(1)), 1);
        assert_eq!(sizes(&[u64::MAX, u64::MAX], 5, Some(u64::MAX - 1)), 1, "sums saturate, never overflow");
    }
}
