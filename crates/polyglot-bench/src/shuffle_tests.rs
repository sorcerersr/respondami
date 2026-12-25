use crate::shuffle::seeded_shuffle;

fn ids() -> Vec<&'static str> {
    vec!["a", "b", "c", "d", "e", "f", "g", "h"]
}

#[test]
fn same_seed_same_order() {
    let mut first = ids();
    let mut second = ids();
    seeded_shuffle(&mut first, 42);
    seeded_shuffle(&mut second, 42);
    assert_eq!(first, second);
}

#[test]
fn different_seed_different_order() {
    let mut first = ids();
    let mut second = ids();
    seeded_shuffle(&mut first, 42);
    seeded_shuffle(&mut second, 43);
    assert_ne!(first, second);
}

#[test]
fn shuffle_is_a_permutation() {
    let mut items = ids();
    seeded_shuffle(&mut items, 7);
    let mut sorted = items.clone();
    sorted.sort_unstable();
    assert_eq!(sorted, ids());
}

#[test]
fn short_inputs_unchanged() {
    let mut empty: Vec<u8> = Vec::new();
    seeded_shuffle(&mut empty, 1);
    assert_eq!(empty.len(), 0);
    let mut one = vec![9];
    seeded_shuffle(&mut one, 1);
    assert_eq!(one, vec![9]);
}
