use risk_feed::spot_index;

#[test]
fn equal_weight_two_venues_and_reject_disagreement() {
    assert_eq!(spot_index(&[(7000, 200), (3000, 208)], 500), Some(102));
    assert_eq!(spot_index(&[(7000, 200), (3000, 400)], 500), None);
    assert_eq!(spot_index(&[(7000, 201)], 500), Some(101));
    assert_eq!(spot_index(&[], 500), None);
}

#[test]
fn three_venues_keep_weights_and_replace_an_outlier() {
    assert_eq!(
        spot_index(&[(6000, 200), (2000, 206), (2000, 208)], 500),
        Some(101)
    );
    assert_eq!(
        spot_index(&[(6000, 200), (2000, 204), (2000, 600)], 500),
        Some(101)
    );
}

#[test]
fn no_majority_must_not_turn_a_spike_into_an_index() {
    assert_eq!(
        spot_index(&[(4000, 200), (4000, 212), (2000, 2_000_000)], 500),
        None
    );
}
