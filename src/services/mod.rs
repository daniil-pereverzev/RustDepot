//! Services: business rules and transactions. No Telegram types, no HTML.

pub mod admins;
pub mod assets;
pub mod audit;
pub mod catalog;
pub mod categories;
pub mod dialogs;
pub mod emoji;
#[cfg(feature = "importer")]
pub mod importer;
pub mod localization;
pub mod materials;
pub mod modules;
pub mod settings;
pub mod stats;
pub mod statuses;

/// Direction for moving an item within an ordered list (categories, statuses).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MoveDirection {
    Up,
    Down,
}

/// Shared reorder logic (single system, AGENTS.md §5): compute the new id
/// order after moving `id` one step in `direction`.
/// Returns `None` when the move is a no-op (list edge) or `id` is absent.
pub fn reordered_ids(ids: &[i64], id: i64, direction: MoveDirection) -> Option<Vec<i64>> {
    let index = ids.iter().position(|x| *x == id)?;
    let target = match direction {
        MoveDirection::Up if index > 0 => index - 1,
        MoveDirection::Down if index + 1 < ids.len() => index + 1,
        _ => return None,
    };
    let mut ordered = ids.to_vec();
    ordered.swap(index, target);
    Some(ordered)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reordered_ids_moves_and_handles_edges() {
        let ids = vec![1, 2, 3];
        assert_eq!(
            reordered_ids(&ids, 1, MoveDirection::Down),
            Some(vec![2, 1, 3])
        );
        assert_eq!(
            reordered_ids(&ids, 3, MoveDirection::Up),
            Some(vec![1, 3, 2])
        );
        assert_eq!(reordered_ids(&ids, 1, MoveDirection::Up), None, "top edge");
        assert_eq!(
            reordered_ids(&ids, 3, MoveDirection::Down),
            None,
            "bottom edge"
        );
        assert_eq!(reordered_ids(&ids, 99, MoveDirection::Up), None, "absent");
    }
}
