//! 分级算法库测试（T1012）：测试名均含 `classification`，供
//! `cargo test -p hgis-map classification` 选中。
//!
//! 参考口径：
//! - 等间隔：`min + (max - min) * i / k`；
//! - 分位数：numpy 默认线性插值（R type 7，`h = p * (n - 1)`）；
//! - 自然断点（Jenks）：Fisher-Jenks 最优分割（最小类内平方和），小样本用穷举分割对照；
//! - 标准差：`mean + (i - k/2) * std`（内部断点，总体标准差），两端取样本 min/max；
//! - 几何间隔：`min * (max / min)^(i/k)`（要求 min > 0）；
//! - 手动断点：内部断点严格递增且位于样本范围内。
//!
//! 边界约定：区间为左开右闭 `(b_i, b_{i+1}]`（第一级含 min），即断点值归入较低一级；
//! 最大值归入最后一级。

use std::time::{Duration, Instant};

use hgis_core::{HgisError, Result};

use super::*;

fn approx(a: f64, b: f64, tol: f64) -> bool {
    (a - b).abs() <= tol
}

fn assert_breaks(actual: &[f64], expected: &[f64], tol: f64) {
    assert_eq!(
        actual.len(),
        expected.len(),
        "断点数量不一致: 实际 {actual:?}，期望 {expected:?}"
    );
    for (index, (a, e)) in actual.iter().zip(expected).enumerate() {
        assert!(
            approx(*a, *e, tol),
            "第 {index} 个断点不一致: 实际 {a}，期望 {e}（容差 {tol}）"
        );
    }
}

fn is_invalid_input<T: std::fmt::Debug>(result: Result<T>) -> bool {
    matches!(result, Err(HgisError::InvalidInput(_)))
}

fn exact() -> ClassificationOptions {
    ClassificationOptions {
        sampling: SamplingPolicy::Disabled,
        max_samples: ClassificationOptions::DEFAULT_MAX_SAMPLES,
    }
}

#[test]
fn classification_equal_interval_matches_reference() {
    let values: Vec<f64> = (0..=100).map(|v| v as f64).collect();
    let method = ClassificationMethod::EqualInterval { classes: 4 };
    let result = classify(&values, &method, exact()).expect("等间隔分类成功");
    assert_breaks(&result.breaks, &[0.0, 25.0, 50.0, 75.0, 100.0], 1e-12);
    assert_eq!(result.classes.len(), 4);
    assert_eq!(result.valid_count, 101);
    assert_eq!(result.ignored_count, 0);
    assert!(!result.sampled);

    let values = [-10.0, 2.0, 5.0, 30.0];
    let result = classify(
        &values,
        &ClassificationMethod::EqualInterval { classes: 2 },
        exact(),
    )
    .expect("等间隔分类成功");
    assert_breaks(&result.breaks, &[-10.0, 10.0, 30.0], 1e-12);
    assert_eq!(result.classes[0].count, 3); // -10, 2, 5 都 <= 10
    assert_eq!(result.classes[1].count, 1); // 30
}

#[test]
fn classification_quantile_matches_numpy_linear_reference() {
    // numpy.percentile([1..10], [0, 25, 50, 75, 100]) = [1, 3.25, 5.5, 7.75, 10]
    let values: Vec<f64> = (1..=10).map(|v| v as f64).collect();
    let result = classify(
        &values,
        &ClassificationMethod::Quantile { classes: 4 },
        exact(),
    )
    .expect("分位数分类成功");
    assert_breaks(&result.breaks, &[1.0, 3.25, 5.5, 7.75, 10.0], 1e-12);
    assert_eq!(result.classes.len(), 4);
    assert_eq!(
        result.classes.iter().map(|c| c.count).sum::<usize>(),
        values.len()
    );

    // 乱序输入应与排序输入一致
    let shuffled = [7.0, 2.0, 9.0, 1.0, 10.0, 4.0, 6.0, 3.0, 8.0, 5.0];
    let again = classify(
        &shuffled,
        &ClassificationMethod::Quantile { classes: 4 },
        exact(),
    )
    .expect("分位数分类成功");
    assert_breaks(&again.breaks, &result.breaks, 1e-12);
}

#[test]
fn classification_jenks_matches_exhaustive_reference() {
    // 手工可验证：两个明显簇 [1,2,3] 与 [10,11,12]，2 级自然断点应为 3（3 与 10 之间）。
    let values = [1.0, 2.0, 3.0, 10.0, 11.0, 12.0];
    let result = classify(
        &values,
        &ClassificationMethod::Jenks { classes: 2 },
        exact(),
    )
    .expect("Jenks 分类成功");
    assert_breaks(&result.breaks, &[1.0, 3.0, 12.0], 1e-12);
    assert_eq!(result.classes[0].count, 3);
    assert_eq!(result.classes[1].count, 3);

    // 穷举所有分割对照（独立于动态规划实现）。
    fn sse(values: &[f64]) -> f64 {
        let mean = values.iter().sum::<f64>() / values.len() as f64;
        values.iter().map(|v| (v - mean).powi(2)).sum()
    }
    fn exhaustive(sorted: &[f64], k: usize) -> Vec<f64> {
        let n = sorted.len();
        let mut best_cost = f64::INFINITY;
        let mut best_breaks = Vec::new();
        fn choose(
            sorted: &[f64],
            k: usize,
            start: usize,
            cuts: &mut Vec<usize>,
            best_cost: &mut f64,
            best_breaks: &mut Vec<f64>,
            sse_fn: &dyn Fn(&[f64]) -> f64,
        ) {
            let n = sorted.len();
            if k == 1 {
                let mut cost = 0.0;
                let mut from = 0;
                let mut ends = cuts.clone();
                ends.push(n);
                for end in ends {
                    cost += sse_fn(&sorted[from..end]);
                    from = end;
                }
                if cost < *best_cost - 1e-12 {
                    *best_cost = cost;
                    *best_breaks = cuts.iter().map(|&c| sorted[c - 1]).collect();
                }
                return;
            }
            // 当前段至少 1 个元素，剩余 k-1 段至少 k-1 个元素
            for end in start + 1..=n - (k - 1) {
                cuts.push(end);
                choose(sorted, k - 1, end, cuts, best_cost, best_breaks, sse_fn);
                cuts.pop();
            }
        }
        let mut cuts = Vec::new();
        choose(
            sorted,
            k,
            0,
            &mut cuts,
            &mut best_cost,
            &mut best_breaks,
            &sse,
        );
        let mut breaks = vec![sorted[0]];
        breaks.extend(best_breaks);
        breaks.push(sorted[n - 1]);
        breaks
    }

    let cases: &[(&[f64], usize)] = &[
        (&[1.0, 2.0, 3.0, 10.0, 11.0, 12.0], 2),
        (&[1.0, 2.0, 3.0, 10.0, 11.0, 12.0, 20.0, 21.0], 3),
        (&[2.0, 4.0, 6.0, 8.0, 20.0, 22.0, 24.0, 40.0, 42.0], 3),
        (&[1.0, 5.0, 6.0, 7.0, 8.0, 20.0, 21.0, 22.0, 23.0, 50.0], 4),
        (&[3.0, 9.0, 10.0, 15.0, 16.0, 17.0, 30.0, 31.0], 2),
    ];
    for (values, classes) in cases {
        let mut sorted = values.to_vec();
        sorted.sort_by(f64::total_cmp);
        let expected = exhaustive(&sorted, *classes);
        let result = classify(
            values,
            &ClassificationMethod::Jenks { classes: *classes },
            exact(),
        )
        .expect("Jenks 分类成功");
        assert_breaks(&result.breaks, &expected, 1e-9);
    }
}

#[test]
fn classification_standard_deviation_matches_reference() {
    // [1..5]：均值 3，总体标准差 sqrt(2)
    let values = [1.0, 2.0, 3.0, 4.0, 5.0];
    let std = (2.0_f64).sqrt();
    let result = classify(
        &values,
        &ClassificationMethod::StandardDeviation { classes: 3 },
        exact(),
    )
    .expect("标准差分类成功");
    assert_breaks(
        &result.breaks,
        &[1.0, 3.0 - 0.5 * std, 3.0 + 0.5 * std, 5.0],
        1e-12,
    );
    assert_eq!(result.classes.len(), 3);

    let result = classify(
        &values,
        &ClassificationMethod::StandardDeviation { classes: 2 },
        exact(),
    )
    .expect("标准差分类成功");
    assert_breaks(&result.breaks, &[1.0, 3.0, 5.0], 1e-12);

    let result = classify(
        &values,
        &ClassificationMethod::StandardDeviation { classes: 4 },
        exact(),
    )
    .expect("标准差分类成功");
    assert_breaks(
        &result.breaks,
        &[1.0, 3.0 - std, 3.0, 3.0 + std, 5.0],
        1e-12,
    );
}

#[test]
fn classification_geometric_interval_matches_reference() {
    let values = [1.0, 10.0, 100.0, 1000.0];
    let result = classify(
        &values,
        &ClassificationMethod::GeometricInterval { classes: 3 },
        exact(),
    )
    .expect("几何间隔分类成功");
    assert_breaks(&result.breaks, &[1.0, 10.0, 100.0, 1000.0], 1e-9);

    let values = [1.0, 1000.0];
    let result = classify(
        &values,
        &ClassificationMethod::GeometricInterval { classes: 2 },
        exact(),
    )
    .expect("几何间隔分类成功");
    let ratio = 1000.0_f64.sqrt();
    assert_breaks(&result.breaks, &[1.0, ratio, 1000.0], 1e-9);

    // 非正值拒绝
    let values = [0.0, 1.0, 2.0];
    assert!(is_invalid_input(classify(
        &values,
        &ClassificationMethod::GeometricInterval { classes: 2 },
        exact()
    )));
    let values = [-1.0, 1.0, 2.0];
    assert!(is_invalid_input(classify(
        &values,
        &ClassificationMethod::GeometricInterval { classes: 2 },
        exact()
    )));
}

#[test]
fn classification_manual_breaks_validation_and_boundaries() {
    let values = [0.0, 1.0, 2.0, 3.0, 4.0];
    let method = ClassificationMethod::Manual {
        breaks: vec![1.0, 3.0],
    };
    method.validate().expect("合法手动断点");
    let result = classify(&values, &method, exact()).expect("手动分类成功");
    assert_breaks(&result.breaks, &[0.0, 1.0, 3.0, 4.0], 1e-12);
    assert_eq!(result.classes.len(), 3);
    // 左开右闭：1 归第一级，3 归第二级
    assert_eq!(result.classes[0].count, 2); // 0,1
    assert_eq!(result.classes[1].count, 2); // 2,3
    assert_eq!(result.classes[2].count, 1); // 4

    // 乱序/重复/非有限
    assert!(
        ClassificationMethod::Manual {
            breaks: vec![3.0, 1.0]
        }
        .validate()
        .is_err()
    );
    assert!(
        ClassificationMethod::Manual {
            breaks: vec![1.0, 1.0]
        }
        .validate()
        .is_err()
    );
    assert!(
        ClassificationMethod::Manual {
            breaks: vec![f64::NAN]
        }
        .validate()
        .is_err()
    );
    assert!(
        ClassificationMethod::Manual {
            breaks: vec![f64::INFINITY]
        }
        .validate()
        .is_err()
    );

    // 超出样本范围/等于端点：拒绝
    for breaks in [vec![-1.0], vec![5.0], vec![0.0], vec![4.0]] {
        let method = ClassificationMethod::Manual { breaks };
        assert!(
            is_invalid_input(classify(&values, &method, exact())),
            "越界手动断点应拒绝"
        );
    }

    // 空断点 = 单级
    let method = ClassificationMethod::Manual { breaks: vec![] };
    let result = classify(&values, &method, exact()).expect("空手动断点");
    assert_breaks(&result.breaks, &[0.0, 4.0], 1e-12);
    assert_eq!(result.classes.len(), 1);
    assert_eq!(result.classes[0].count, 5);
}

#[test]
fn classification_ignores_nan_and_infinities() {
    let values = [
        1.0,
        f64::NAN,
        2.0,
        f64::INFINITY,
        3.0,
        f64::NEG_INFINITY,
        4.0,
    ];
    let result = classify(
        &values,
        &ClassificationMethod::EqualInterval { classes: 3 },
        exact(),
    )
    .expect("含非有限值分类成功");
    assert_eq!(result.valid_count, 4);
    assert_eq!(result.ignored_count, 3);
    assert_eq!(result.min, 1.0);
    assert_eq!(result.max, 4.0);
    assert_breaks(&result.breaks, &[1.0, 2.0, 3.0, 4.0], 1e-12);
    assert_eq!(result.classes.iter().map(|c| c.count).sum::<usize>(), 4);
}

#[test]
fn classification_empty_or_no_valid_values_errors() {
    let method = ClassificationMethod::EqualInterval { classes: 3 };
    assert!(is_invalid_input(classify(&[], &method, exact())));
    let nan_only = [f64::NAN, f64::INFINITY, f64::NEG_INFINITY];
    assert!(is_invalid_input(classify(&nan_only, &method, exact())));
}

#[test]
fn classification_class_count_validation() {
    for method in [
        ClassificationMethod::EqualInterval { classes: 0 },
        ClassificationMethod::Quantile { classes: 0 },
        ClassificationMethod::Jenks { classes: 0 },
        ClassificationMethod::StandardDeviation { classes: 0 },
        ClassificationMethod::GeometricInterval { classes: 0 },
    ] {
        assert!(method.validate().is_err());
        assert!(is_invalid_input(classify(
            &[1.0, 2.0, 3.0],
            &method,
            exact()
        )));
    }
    let options = ClassificationOptions {
        sampling: SamplingPolicy::Auto,
        max_samples: 1,
    };
    assert!(is_invalid_input(classify(
        &[1.0, 2.0, 3.0],
        &ClassificationMethod::Quantile { classes: 2 },
        options
    )));
    assert_eq!(
        ClassificationMethod::Manual {
            breaks: vec![1.0, 2.0]
        }
        .class_count(),
        3
    );
    assert_eq!(
        ClassificationMethod::EqualInterval { classes: 5 }.class_count(),
        5
    );
}

#[test]
fn classification_all_equal_values_collapse_to_single_class() {
    let values = [7.5, 7.5, f64::NAN, 7.5];
    for method in [
        ClassificationMethod::EqualInterval { classes: 4 },
        ClassificationMethod::Quantile { classes: 4 },
        ClassificationMethod::Jenks { classes: 4 },
        ClassificationMethod::StandardDeviation { classes: 4 },
        ClassificationMethod::GeometricInterval { classes: 4 },
        ClassificationMethod::Manual { breaks: vec![] },
    ] {
        let result = classify(&values, &method, exact()).expect("全相同值分类成功");
        assert_breaks(&result.breaks, &[7.5, 7.5], 0.0);
        assert_eq!(result.classes.len(), 1);
        assert_eq!(result.classes[0].count, 3);
        assert_eq!(result.classes[0].min, Some(7.5));
        assert_eq!(result.classes[0].max, Some(7.5));
        assert_eq!(result.classes[0].mean, Some(7.5));
        assert_eq!(result.classes[0].std_dev, Some(0.0));
    }
    // 全相同值 + 非空手动断点 -> 无合法内部断点
    assert!(is_invalid_input(classify(
        &values,
        &ClassificationMethod::Manual { breaks: vec![7.5] },
        exact()
    )));
}

#[test]
fn classification_classes_exceed_unique_values() {
    let values = [1.0, 1.0, 2.0, 2.0, 3.0];
    for method in [
        ClassificationMethod::EqualInterval { classes: 6 },
        ClassificationMethod::Quantile { classes: 6 },
        ClassificationMethod::Jenks { classes: 6 },
        ClassificationMethod::StandardDeviation { classes: 6 },
        ClassificationMethod::GeometricInterval { classes: 6 },
    ] {
        let result = classify(&values, &method, exact()).expect("级数超过唯一值数不报错");
        assert!(
            !result.classes.is_empty() && result.classes.len() <= 6,
            "有效级数应在 1..=请求级数"
        );
        assert_eq!(result.classes.iter().map(|c| c.count).sum::<usize>(), 5);
        assert_eq!(
            result.classes.iter().filter(|c| c.count > 0).count(),
            3,
            "3 个唯一值都有归属"
        );
        assert_eq!(result.valid_count, 5);
        // 所有断点有限且非递减，首尾为 min/max
        assert!(result.breaks.iter().all(|b| b.is_finite()));
        assert!(result.breaks.windows(2).all(|w| w[0] <= w[1]));
        assert_eq!(result.breaks.first().copied(), Some(1.0));
        assert_eq!(result.breaks.last().copied(), Some(3.0));
    }
}

#[test]
fn classification_class_stats_and_boundary_assignment() {
    let values = [1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 10.0];
    let method = ClassificationMethod::EqualInterval { classes: 2 };
    let result = classify(&values, &method, exact()).expect("分类成功");
    // 断点 5.5 -> 1..=5 归第一级，6..=10 归第二级
    assert_breaks(&result.breaks, &[1.0, 5.5, 10.0], 1e-12);
    assert_eq!(result.classes.len(), 2);
    let first = &result.classes[0];
    assert_eq!(first.count, 5);
    assert_eq!(first.min, Some(1.0));
    assert_eq!(first.max, Some(5.0));
    assert!(approx(first.mean.unwrap(), 3.0, 1e-12));
    assert!(approx(first.std_dev.unwrap(), (2.0_f64).sqrt(), 1e-12));
    let second = &result.classes[1];
    assert_eq!(second.count, 5);
    assert_eq!(second.min, Some(6.0));
    assert_eq!(second.max, Some(10.0));
    assert!(approx(second.mean.unwrap(), 8.0, 1e-12));

    // class_index：边界值归较低一级；max 归最后一级；越界/NaN -> None
    assert_eq!(result.class_index(5.5), Some(0));
    assert_eq!(result.class_index(5.5 + 1e-9), Some(1));
    assert_eq!(result.class_index(1.0), Some(0));
    assert_eq!(result.class_index(10.0), Some(1));
    assert_eq!(result.class_index(0.999), None);
    assert_eq!(result.class_index(10.001), None);
    assert_eq!(result.class_index(f64::NAN), None);
    assert_eq!(result.class_index(f64::INFINITY), None);
    assert_eq!(result.class_count(), 2);

    // 空级统计为 None
    let tricky = [1.0, 1.0, 2.0, 2.0, 3.0];
    let result = classify(
        &tricky,
        &ClassificationMethod::Quantile { classes: 5 },
        exact(),
    )
    .expect("分类成功");
    assert!(result.classes.iter().any(|c| c.count == 0));
    for class in result.classes.iter().filter(|c| c.count == 0) {
        assert_eq!(class.min, None);
        assert_eq!(class.max, None);
        assert_eq!(class.mean, None);
        assert_eq!(class.std_dev, None);
    }
}

#[test]
fn classification_sampling_policy_and_determinism() {
    let values: Vec<f64> = (0..2_000)
        .map(|i| ((i * 7919) % 10_000) as f64 / 37.0)
        .collect();

    // 关闭抽样：使用全部值
    let exact_result = classify(
        &values,
        &ClassificationMethod::Jenks { classes: 5 },
        exact(),
    )
    .expect("精确 Jenks 成功");
    assert!(!exact_result.sampled);
    assert_eq!(exact_result.sample_size, values.len());

    // 自动抽样：大样本抽样，且同输入多次运行完全一致
    let options = ClassificationOptions {
        sampling: SamplingPolicy::Auto,
        max_samples: 512,
    };
    let sampled_a = classify(
        &values,
        &ClassificationMethod::Jenks { classes: 5 },
        options,
    )
    .expect("抽样 Jenks 成功");
    let sampled_b = classify(
        &values,
        &ClassificationMethod::Jenks { classes: 5 },
        options,
    )
    .expect("抽样 Jenks 成功");
    assert!(sampled_a.sampled);
    assert_eq!(sampled_a.sample_size, 512);
    assert_eq!(sampled_a.breaks, sampled_b.breaks);
    assert_eq!(sampled_a.classes, sampled_b.classes);
    // 分位数同样走抽样，结果确定
    let q_a = classify(
        &values,
        &ClassificationMethod::Quantile { classes: 5 },
        options,
    )
    .expect("抽样分位数成功");
    let q_b = classify(
        &values,
        &ClassificationMethod::Quantile { classes: 5 },
        options,
    )
    .expect("抽样分位数成功");
    assert!(q_a.sampled);
    assert_eq!(q_a.breaks, q_b.breaks);

    // 不需要排序的算法不受抽样影响（始终用全量极值）
    let eq = classify(
        &values,
        &ClassificationMethod::EqualInterval { classes: 5 },
        options,
    )
    .expect("等间隔成功");
    assert!(!eq.sampled);
    assert_eq!(eq.sample_size, values.len());

    // 小数据量下 Auto 不抽样，与 Disabled 结果一致
    let small = [1.0, 2.0, 3.0];
    let auto = classify(
        &small,
        &ClassificationMethod::Quantile { classes: 2 },
        options,
    )
    .expect("小样本分位数成功");
    let exact_small = classify(
        &small,
        &ClassificationMethod::Quantile { classes: 2 },
        exact(),
    )
    .expect("精确分位数成功");
    assert!(!auto.sampled);
    assert_eq!(auto.breaks, exact_small.breaks);
    assert_eq!(auto.sample_size, 3);
}

#[test]
fn classification_serialization_roundtrip() {
    let method = ClassificationMethod::Manual {
        breaks: vec![1.0, 2.0],
    };
    let json = serde_json::to_string(&method).expect("序列化");
    let back: ClassificationMethod = serde_json::from_str(&json).expect("反序列化");
    assert_eq!(method, back);

    let result = classify(
        &[1.0, 2.0, 3.0],
        &ClassificationMethod::EqualInterval { classes: 2 },
        exact(),
    )
    .expect("分类成功");
    let json = serde_json::to_string(&result).expect("序列化结果");
    let back: Classification = serde_json::from_str(&json).expect("反序列化结果");
    assert_eq!(result, back);
}

#[test]
fn classification_million_values_under_500ms() {
    // 确定性伪随机百万值（LCG），无外部随机依赖。
    let mut state: u64 = 0x9E37_79B9_7F4A_7C15;
    let mut values = Vec::with_capacity(1_000_000);
    for _ in 0..1_000_000 {
        state = state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        let unit = ((state >> 11) as f64) / ((1_u64 << 53) as f64);
        values.push(unit * 1000.0);
    }

    // 默认 Auto 抽样（2048）
    let methods = [
        ClassificationMethod::EqualInterval { classes: 5 },
        ClassificationMethod::Quantile { classes: 5 },
        ClassificationMethod::Jenks { classes: 5 },
        ClassificationMethod::StandardDeviation { classes: 5 },
        ClassificationMethod::GeometricInterval { classes: 5 },
        ClassificationMethod::Manual {
            breaks: vec![200.0, 400.0, 600.0, 800.0],
        },
    ];
    for method in &methods {
        let start = Instant::now();
        let result =
            classify(&values, method, ClassificationOptions::default()).expect("百万值分类成功");
        let elapsed = start.elapsed();
        assert_eq!(result.valid_count, 1_000_000);
        assert_eq!(
            result.classes.iter().map(|c| c.count).sum::<usize>(),
            1_000_000
        );
        assert!(
            elapsed < Duration::from_millis(500),
            "百万值分级 {method:?} 超时: {elapsed:?}"
        );
    }
}

#[test]
fn classification_jenks_sampling_improves_representativeness_on_order() {
    // 均匀分布百万值，抽样 Jenks 的断点应接近等间隔（误差 5% 以内），说明抽样可用。
    let mut state: u64 = 42;
    let mut values = Vec::with_capacity(1_000_000);
    for _ in 0..1_000_000 {
        state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
        let unit = ((state >> 11) as f64) / ((1_u64 << 53) as f64);
        values.push(unit * 100.0);
    }
    let start = Instant::now();
    let result = classify(
        &values,
        &ClassificationMethod::Jenks { classes: 4 },
        ClassificationOptions::default(),
    )
    .expect("百万值 Jenks 成功");
    assert!(result.sampled);
    assert!(start.elapsed() < Duration::from_millis(500));
    let targets = [25.0, 50.0, 75.0];
    for (actual, expected) in result.breaks[1..4].iter().zip(targets) {
        assert!(
            (actual - expected).abs() < 5.0,
            "抽样 Jenks 断点 {actual} 与均匀分位 {expected} 偏差过大"
        );
    }
}
