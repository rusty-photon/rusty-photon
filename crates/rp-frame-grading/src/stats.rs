//! The order statistics the grades rest on.

/// The median of `values`, the mean of the middle two for an even count;
/// `None` for none.
pub fn median(mut values: Vec<f64>) -> Option<f64> {
    values.sort_by(f64::total_cmp);
    let middle = values.len() / 2;
    let upper = *values.get(middle)?;
    if values.len() % 2 == 1 {
        return Some(upper);
    }
    let lower = *values.get(middle.checked_sub(1)?)?;
    Some(f64::midpoint(lower, upper))
}

/// The second lowest of `values`; `None` for fewer than two.
pub fn second_lowest(mut values: Vec<f64>) -> Option<f64> {
    values.sort_by(f64::total_cmp);
    values.get(1).copied()
}

/// The second highest of `values`; `None` for fewer than two.
pub fn second_highest(mut values: Vec<f64>) -> Option<f64> {
    values.sort_by(|one, other| other.total_cmp(one));
    values.get(1).copied()
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn the_median_of_an_odd_count_is_the_middle_one() {
        assert_eq!(median(vec![3.0, 1.0, 2.0]), Some(2.0));
    }

    #[test]
    fn the_median_of_an_even_count_is_the_mean_of_the_middle_two() {
        assert_eq!(median(vec![4.0, 1.0, 2.0, 3.0]), Some(2.5));
    }

    #[test]
    fn nothing_has_no_median() {
        assert_eq!(median(Vec::new()), None);
    }

    #[test]
    fn the_second_lowest_and_the_second_highest_need_two() {
        assert_eq!(second_lowest(vec![5.0]), None);
        assert_eq!(second_highest(vec![5.0]), None);
        assert_eq!(second_lowest(vec![5.0, 1.0, 3.0]), Some(3.0));
        assert_eq!(second_highest(vec![5.0, 1.0, 3.0]), Some(3.0));
        assert_eq!(second_highest(vec![5.0, 1.0, 3.0, 4.0]), Some(4.0));
    }
}
