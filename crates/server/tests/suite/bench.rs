use sb_server::bench::percentile;

#[test]
fn percentiles_are_values_that_occurred() {
    let values: Vec<u32> = (1..=200).collect();
    assert_eq!(percentile(&values, 500), Some(100));
    assert_eq!(percentile(&values, 990), Some(198));
    assert_eq!(percentile(&values, 999), Some(200));
    assert_eq!(percentile(&values, 1000), Some(200));
    assert_eq!(percentile(&[7], 500), Some(7));
    assert_eq!(percentile::<u32>(&[], 500), None);
}
