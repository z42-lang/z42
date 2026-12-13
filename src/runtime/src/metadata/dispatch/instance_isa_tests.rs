#[test]
fn strided_argument_groups_spread_across_slots() {
    for stride in [1, 32, 64, 128] {
        let mut seen = [false; 32];
        for i in 0..16 {
            let index = super::slot((3, 9 + i * stride, 7));
            assert!(!seen[index], "slot collision for stride {stride}");
            seen[index] = true;
        }
    }
}
