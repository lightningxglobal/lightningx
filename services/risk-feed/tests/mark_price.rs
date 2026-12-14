use risk_feed::weighted_mark;

#[test]
fn arithmetic_renormalizes_eligible_inputs() {
    let internal = (40, 9_900_000_000, 10_100_000_000);
    let binance = (40, 10_200_000_000, 10_400_000_000);
    let okx = (20, 11_300_000_000, 11_500_000_000);
    assert_eq!(
        weighted_mark([internal, binance, okx], 1_000_000),
        Some(10_400_000_000)
    );
    assert_eq!(
        weighted_mark([binance, okx], 1_000_000),
        Some(10_667_000_000)
    );
    assert_eq!(weighted_mark([okx], 1_000_000), Some(11_400_000_000));
    assert_eq!(weighted_mark([], 1_000_000), None);
}

#[test]
fn rounding_occurs_after_weighting_the_two_sides() {
    assert_eq!(
        weighted_mark([(40, 100, 101), (60, 101, 102)], 2),
        Some(102)
    );
}
