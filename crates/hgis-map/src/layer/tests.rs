//! 图层模型测试（T1003）：所有测试名都包含 `layers`，供 `cargo test -p hgis-map layers` 选中。
//!
//! 覆盖：比例范围边界与非法校验、锁定粒度与继承、选择模式与显示模式、组图层显隐/嵌套/
//! 展开折叠、有效可见性、比例切换时结构与顺序稳定（无闪烁的模型层保证）、扁平化顺序、
//! 上移/下移/置顶/置底/组内移动/移出组与越界处理、插入/移除/ID 唯一、序列化 round-trip。

use std::collections::BTreeSet;

use hgis_core::{HgisError, Result};

use super::*;

fn feature(id: LayerId, name: &str) -> LayerNode {
    LayerNode::Feature(FeatureLayer::new(id, name).expect("合法要素图层"))
}

fn basemap(id: LayerId, name: &str) -> LayerNode {
    LayerNode::Basemap(BasemapLayer::new(id, name).expect("合法底图图层"))
}

fn group(id: LayerId, name: &str, children: Vec<LayerNode>) -> LayerNode {
    let mut group = GroupLayer::new(id, name).expect("合法组图层");
    group.children = children;
    LayerNode::Group(group)
}

fn hits(ids: &[FeatureId]) -> BTreeSet<FeatureId> {
    ids.iter().copied().collect()
}

fn flat_ids(layers: &MapLayers) -> Vec<LayerId> {
    layers.flatten().into_iter().map(|layer| layer.id).collect()
}

fn root_ids(layers: &MapLayers) -> Vec<LayerId> {
    layers.roots().iter().map(LayerNode::id).collect()
}

fn child_ids(layers: &MapLayers, group_id: LayerId) -> Vec<LayerId> {
    layers
        .find(group_id)
        .expect("组存在")
        .children()
        .iter()
        .map(LayerNode::id)
        .collect()
}

/// 去掉派生运行态字段（`effective_visible` / `in_scale` / `scale_denominator`）后的结构 JSON。
fn structure(layers: &MapLayers) -> serde_json::Value {
    fn strip(value: &mut serde_json::Value) {
        match value {
            serde_json::Value::Object(map) => {
                map.remove("effective_visible");
                map.remove("in_scale");
                for child in map.values_mut() {
                    strip(child);
                }
            }
            serde_json::Value::Array(items) => {
                for item in items {
                    strip(item);
                }
            }
            _ => {}
        }
    }

    let mut value = serde_json::to_value(layers).expect("序列化结构");
    strip(&mut value);
    value
        .as_object_mut()
        .expect("顶层是对象")
        .remove("scale_denominator");
    value
}

fn is_invalid_input<T: std::fmt::Debug>(result: Result<T>) -> bool {
    matches!(result, Err(HgisError::InvalidInput(_)))
}

#[test]
fn layers_scale_range_boundaries_and_validation() {
    let range = ScaleRange::between(1000.0, 5000.0).expect("合法范围");
    assert_eq!(range.min_denominator(), Some(1000.0));
    assert_eq!(range.max_denominator(), Some(5000.0));
    assert!(!range.is_unbounded());
    // 闭区间：两端边界都可见。
    assert!(range.contains(1000.0));
    assert!(range.contains(2500.0));
    assert!(range.contains(5000.0));
    assert!(!range.contains(999.0));
    assert!(!range.contains(5000.001));
    // 非法分母一律不可见。
    assert!(!range.contains(0.0));
    assert!(!range.contains(-100.0));
    assert!(!range.contains(f64::NAN));
    assert!(!range.contains(f64::INFINITY));
    assert!(!range.contains(f64::NEG_INFINITY));

    // 单边范围。
    let min_only = ScaleRange::new(Some(2000.0), None).expect("只有放大极限");
    assert!(min_only.contains(2000.0));
    assert!(min_only.contains(1.0e9));
    assert!(!min_only.contains(1999.9));
    let max_only = ScaleRange::new(None, Some(300.0)).expect("只有缩小极限");
    assert!(max_only.contains(1.0e-6));
    assert!(max_only.contains(300.0));
    assert!(!max_only.contains(300.1));

    // 默认不限。
    let all = ScaleRange::all();
    assert!(all.is_unbounded());
    assert_eq!(ScaleRange::default(), all);
    assert!(all.contains(1.0));
    assert!(all.contains(1.0e12));
    assert!(!all.contains(0.0));

    // 非法范围被拒绝。
    assert!(is_invalid_input(ScaleRange::between(5000.0, 1000.0)));
    assert!(is_invalid_input(ScaleRange::new(Some(0.0), None)));
    assert!(is_invalid_input(ScaleRange::new(Some(-1.0), None)));
    assert!(is_invalid_input(ScaleRange::new(None, Some(0.0))));
    assert!(is_invalid_input(ScaleRange::new(None, Some(f64::NAN))));
    assert!(is_invalid_input(ScaleRange::new(Some(f64::INFINITY), None)));
    // 相等的上下限合法（只在极窄比例可见）。
    let exact = ScaleRange::between(1000.0, 1000.0).expect("相等边界合法");
    assert!(exact.contains(1000.0));
    assert!(!exact.contains(1000.1));

    // 派生修改不破坏原值，非法修改被拒绝。
    assert_eq!(
        range.with_min(Some(100.0)).unwrap().min_denominator(),
        Some(100.0)
    );
    assert_eq!(range.with_max(None).unwrap().max_denominator(), None);
    assert!(is_invalid_input(range.with_min(Some(6000.0))));
    assert!(is_invalid_input(range.with_max(Some(500.0))));
    assert_eq!(range, ScaleRange::between(1000.0, 5000.0).unwrap());

    // 序列化：无限范围省略字段；反序列化同样校验。
    assert_eq!(serde_json::to_string(&all).unwrap(), "{}");
    let parsed: ScaleRange =
        serde_json::from_str(r#"{"min_denominator":1000.0,"max_denominator":5000.0}"#)
            .expect("合法 JSON 反序列化");
    assert_eq!(parsed, range);
    let bad_range: std::result::Result<ScaleRange, _> =
        serde_json::from_str(r#"{"min_denominator":500.0,"max_denominator":100.0}"#);
    assert!(bad_range.is_err());
    let zero_range: std::result::Result<ScaleRange, _> =
        serde_json::from_str(r#"{"max_denominator":0.0}"#);
    assert!(zero_range.is_err());
}

#[test]
fn layers_lock_granularity_inheritance_and_guards() {
    assert!(LayerLock::NONE.is_empty());
    assert!(!LayerLock::NONE.is_locked());
    assert!(LayerLock::NONE.can_edit_content());
    assert!(LayerLock::NONE.can_edit_position());
    assert_eq!(LayerLock::default(), LayerLock::NONE);

    // 内容锁定只禁止内容编辑，位置仍可编辑。
    assert!(LayerLock::CONTENT.is_locked());
    assert!(LayerLock::CONTENT.locks_content());
    assert!(!LayerLock::CONTENT.locks_position());
    assert!(!LayerLock::CONTENT.can_edit_content());
    assert!(LayerLock::CONTENT.can_edit_position());

    // 位置锁定只禁止移动/缩放，内容仍可编辑。
    assert!(LayerLock::POSITION.locks_position());
    assert!(!LayerLock::POSITION.locks_content());
    assert!(LayerLock::POSITION.can_edit_content());
    assert!(!LayerLock::POSITION.can_edit_position());

    assert!(LayerLock::ALL.locks_content());
    assert!(LayerLock::ALL.locks_position());
    assert!(!LayerLock::ALL.can_edit_content());
    assert!(!LayerLock::ALL.can_edit_position());

    // 合并与链式构造。
    assert_eq!(LayerLock::CONTENT | LayerLock::POSITION, LayerLock::ALL);
    assert_eq!(
        LayerLock::CONTENT.union(LayerLock::CONTENT),
        LayerLock::CONTENT
    );
    assert_eq!(
        LayerLock::NONE.union(LayerLock::POSITION),
        LayerLock::POSITION
    );
    assert_eq!(LayerLock::NONE.with_content(true), LayerLock::CONTENT);
    assert_eq!(LayerLock::NONE.with_position(true), LayerLock::POSITION);
    assert_eq!(
        serde_json::to_value(LayerLock::ALL).unwrap(),
        serde_json::json!({"content": true, "position": true})
    );

    // 祖先组锁定向下叠加。
    let locked_group = group(
        10,
        "锁定组",
        vec![
            feature(1, "继承内容锁"),
            feature(2, "自身位置锁").with_lock(LayerLock::POSITION),
        ],
    )
    .with_lock(LayerLock::CONTENT);
    let layers = MapLayers::with_roots(vec![
        locked_group,
        feature(3, "未锁"),
        feature(4, "自身全锁").with_lock(LayerLock::ALL),
    ])
    .expect("合法图层树");

    assert_eq!(layers.effective_lock(1), Some(LayerLock::CONTENT));
    assert_eq!(layers.effective_lock(2), Some(LayerLock::ALL));
    assert_eq!(layers.effective_lock(3), Some(LayerLock::NONE));
    assert_eq!(layers.effective_lock(4), Some(LayerLock::ALL));
    assert_eq!(layers.effective_lock(999), None);

    // 继承内容锁：内容不可编辑，位置可编辑。
    assert!(is_invalid_input(layers.ensure_editable_content(1)));
    assert!(layers.ensure_editable_position(1).is_ok());
    // 祖先内容锁 + 自身位置锁：两者都不可编辑。
    assert!(is_invalid_input(layers.ensure_editable_content(2)));
    assert!(is_invalid_input(layers.ensure_editable_position(2)));
    // 未锁：都可编辑。
    assert!(layers.ensure_editable_content(3).is_ok());
    assert!(layers.ensure_editable_position(3).is_ok());
    // 自身全锁。
    assert!(is_invalid_input(layers.ensure_editable_content(4)));
    assert!(is_invalid_input(layers.ensure_editable_position(4)));
    // 不存在的图层。
    assert!(is_invalid_input(layers.ensure_editable_content(999)));

    // 解除组锁定后子图层恢复可编辑；set_lock 作用于指定节点。
    let mut layers = layers;
    layers.set_lock(10, LayerLock::NONE).expect("更新组锁定");
    assert!(layers.ensure_editable_content(1).is_ok());
    assert!(is_invalid_input(layers.ensure_editable_position(2)));
    layers.set_lock(2, LayerLock::NONE).expect("解除子图层锁定");
    assert!(layers.ensure_editable_position(2).is_ok());
    assert!(is_invalid_input(layers.set_lock(999, LayerLock::ALL)));
    assert_eq!(layers.find(2).unwrap().lock(), LayerLock::NONE);
}

#[test]
fn layers_selection_modes_apply() {
    let current = hits(&[1, 2, 3]);
    let incoming = hits(&[3, 4]);

    // 新建：替换。
    assert_eq!(SelectionMode::New.apply(&current, &incoming), hits(&[3, 4]));
    // 添加：并集。
    assert_eq!(
        SelectionMode::Add.apply(&current, &incoming),
        hits(&[1, 2, 3, 4])
    );
    // 移除：差集。
    assert_eq!(
        SelectionMode::Remove.apply(&current, &incoming),
        hits(&[1, 2])
    );
    // 交集：交集。
    assert_eq!(
        SelectionMode::Intersect.apply(&current, &incoming),
        hits(&[3])
    );

    // 空集合边界。
    let empty = BTreeSet::new();
    assert_eq!(SelectionMode::New.apply(&current, &empty), empty);
    assert_eq!(SelectionMode::Add.apply(&current, &empty), current);
    assert_eq!(SelectionMode::Remove.apply(&empty, &incoming), empty);
    assert_eq!(SelectionMode::Remove.apply(&current, &current), empty);
    assert_eq!(SelectionMode::Intersect.apply(&current, &empty), empty);
    assert_eq!(SelectionMode::Intersect.apply(&empty, &incoming), empty);
    // 命中集合为空时 Remove/Intersect 语义不同。
    assert_eq!(SelectionMode::Intersect.apply(&current, &current), current);

    // 结果按要素 ID 升序去重（BTreeSet 确定性）。
    let duplicated = hits(&[9, 2, 9, 5, 2]);
    let next = SelectionMode::New.apply(&current, &duplicated);
    assert_eq!(next.iter().copied().collect::<Vec<_>>(), vec![2, 5, 9]);

    // apply_into 与 apply 一致，可连续叠加。
    let mut selection = current.clone();
    SelectionMode::Remove.apply_into(&mut selection, &incoming);
    assert_eq!(selection, hits(&[1, 2]));
    SelectionMode::Add.apply_into(&mut selection, &hits(&[7, 8]));
    assert_eq!(selection, hits(&[1, 2, 7, 8]));
    SelectionMode::Intersect.apply_into(&mut selection, &hits(&[2, 7, 99]));
    assert_eq!(selection, hits(&[2, 7]));

    // 默认模式为新建。
    assert_eq!(SelectionMode::default(), SelectionMode::New);
    assert_eq!(
        serde_json::to_string(&SelectionMode::Intersect).unwrap(),
        "\"intersect\""
    );
}

#[test]
fn layers_selection_display_modes_and_feature_state() {
    // 高亮：选中高亮，未选中正常。
    assert_eq!(
        SelectionDisplayMode::Highlight.feature_display(true),
        FeatureDisplay::Highlighted
    );
    assert_eq!(
        SelectionDisplayMode::Highlight.feature_display(false),
        FeatureDisplay::Normal
    );
    // 仅显示选中：未选中隐藏。
    assert_eq!(
        SelectionDisplayMode::OnlySelected.feature_display(true),
        FeatureDisplay::Highlighted
    );
    assert_eq!(
        SelectionDisplayMode::OnlySelected.feature_display(false),
        FeatureDisplay::Hidden
    );
    // 隐藏选中：选中隐藏，未选中正常。
    assert_eq!(
        SelectionDisplayMode::Hidden.feature_display(true),
        FeatureDisplay::Hidden
    );
    assert_eq!(
        SelectionDisplayMode::Hidden.feature_display(false),
        FeatureDisplay::Normal
    );
    assert_eq!(
        SelectionDisplayMode::default(),
        SelectionDisplayMode::Highlight
    );

    // 要素图层：选择集 + 显示模式 + 图层有效可见性共同决定显示状态。
    let layer = FeatureLayer::new(1, "道路")
        .unwrap()
        .with_selection_display(SelectionDisplayMode::OnlySelected)
        .with_selected([10, 12]);
    assert!(layer.is_selected(10));
    assert!(!layer.is_selected(11));
    assert_eq!(layer.feature_display(10), FeatureDisplay::Highlighted);
    assert_eq!(layer.feature_display(12), FeatureDisplay::Highlighted);
    assert_eq!(layer.feature_display(11), FeatureDisplay::Hidden);

    // 图层有效不可见时，无论是否选中都隐藏。
    let hidden = FeatureLayer::new(1, "道路")
        .unwrap()
        .with_visible(false)
        .with_selected([10]);
    assert_eq!(hidden.feature_display(10), FeatureDisplay::Hidden);
    assert_eq!(hidden.feature_display(11), FeatureDisplay::Hidden);

    // 通过 MapLayers 应用选择模式：新建 → 添加 → 移除 → 交集。
    let mut layers = MapLayers::with_roots(vec![
        LayerNode::Feature(
            FeatureLayer::new(1, "道路")
                .unwrap()
                .with_selection_display(SelectionDisplayMode::Hidden),
        ),
        basemap(2, "影像底图"),
    ])
    .expect("合法图层树");
    layers
        .apply_selection(1, SelectionMode::New, &hits(&[1, 2, 3]))
        .unwrap();
    assert_eq!(
        layers.find(1).unwrap().as_feature().unwrap().selected,
        hits(&[1, 2, 3])
    );
    // 隐藏选中模式下，选中要素隐藏、未选中正常。
    assert_eq!(
        layers.feature_display(1, 2).unwrap(),
        FeatureDisplay::Hidden
    );
    assert_eq!(
        layers.feature_display(1, 4).unwrap(),
        FeatureDisplay::Normal
    );

    layers
        .apply_selection(1, SelectionMode::Add, &hits(&[4]))
        .unwrap();
    layers
        .apply_selection(1, SelectionMode::Remove, &hits(&[1, 4]))
        .unwrap();
    layers
        .apply_selection(1, SelectionMode::Intersect, &hits(&[2, 9]))
        .unwrap();
    assert_eq!(
        layers.find(1).unwrap().as_feature().unwrap().selected,
        hits(&[2])
    );

    // 切换显示模式立即影响显示状态。
    layers
        .set_selection_display(1, SelectionDisplayMode::OnlySelected)
        .unwrap();
    assert_eq!(
        layers.feature_display(1, 2).unwrap(),
        FeatureDisplay::Highlighted
    );
    assert_eq!(
        layers.feature_display(1, 9).unwrap(),
        FeatureDisplay::Hidden
    );
    // 清空选择。
    layers
        .apply_selection(1, SelectionMode::New, &BTreeSet::new())
        .unwrap();
    assert_eq!(
        layers.feature_display(1, 2).unwrap(),
        FeatureDisplay::Hidden
    );

    // 底图不参与选择与选择显示；组不支持选择命中。
    assert!(is_invalid_input(layers.apply_selection(
        2,
        SelectionMode::New,
        &hits(&[1])
    )));
    assert!(is_invalid_input(layers.feature_display(2, 1)));
    assert!(is_invalid_input(
        layers.set_selection_display(2, SelectionDisplayMode::OnlySelected)
    ));
    assert!(is_invalid_input(layers.apply_selection(
        999,
        SelectionMode::New,
        &hits(&[1])
    )));
    assert_eq!(layers.find(2).unwrap().selection_display(), None);
    assert_eq!(
        layers.find(1).unwrap().selection_display(),
        Some(SelectionDisplayMode::OnlySelected)
    );
    // 锁定内容不影响选择（锁定只针对编辑）。
    layers.set_lock(1, LayerLock::ALL).unwrap();
    layers
        .apply_selection(1, SelectionMode::New, &hits(&[5]))
        .unwrap();
    assert_eq!(
        layers.find(1).unwrap().as_feature().unwrap().selected,
        hits(&[5])
    );
}
/// 构造覆盖各类可见性约束的嵌套图层树（供显隐与比例切换测试复用）。
///
/// 根：`g1(10, 比例上限 10000)` → [`f1(1, 1000..5000)`, `g2(20, 无限制)` → `f2(4, 下限 500)`]，
/// 另有根级 `f3(2, 无限制)` 与底图 `base(3, 下限 5000)`。
fn sample_scale_layers() -> MapLayers {
    MapLayers::with_roots(vec![
        group(
            10,
            "比例组",
            vec![
                LayerNode::Feature(
                    FeatureLayer::new(1, "放大可见")
                        .unwrap()
                        .with_scale_range(ScaleRange::between(1000.0, 5000.0).unwrap()),
                ),
                group(
                    20,
                    "折叠子组",
                    vec![LayerNode::Feature(
                        FeatureLayer::new(4, "缩小下限")
                            .unwrap()
                            .with_scale_range(ScaleRange::new(Some(500.0), None).unwrap()),
                    )],
                )
                .with_expanded(false),
            ],
        )
        .with_scale_range(ScaleRange::new(None, Some(10000.0)).unwrap()),
        feature(2, "始终可见"),
        LayerNode::Basemap(
            BasemapLayer::new(3, "影像底图")
                .unwrap()
                .with_url("https://tiles.example/{z}/{x}/{y}.png")
                .with_scale_range(ScaleRange::new(Some(5000.0), None).unwrap()),
        ),
    ])
    .expect("合法图层树")
}

#[test]
fn layers_group_visibility_and_scale_propagation() {
    let mut layers = MapLayers::with_roots(vec![
        group(
            10,
            "父组",
            vec![
                group(
                    20,
                    "子组",
                    vec![
                        feature(1, "子组要素A"),
                        LayerNode::Feature(
                            FeatureLayer::new(2, "子组要素B")
                                .unwrap()
                                .with_scale_range(ScaleRange::between(1000.0, 2000.0).unwrap()),
                        ),
                    ],
                ),
                feature(3, "父组要素"),
            ],
        ),
        basemap(4, "底图"),
        feature(5, "隐藏要素").with_visible(false),
    ])
    .expect("合法图层树");

    // 比例未知：不做比例过滤，仅隐藏开关生效。
    assert_eq!(layers.visible_order(), vec![1, 2, 3, 4]);
    assert!(!layers.find(5).unwrap().effective_visible());
    assert!(!layers.find(5).unwrap().visible());

    // 比例 1500：全部在自身范围内。
    layers.apply_scale(Some(1500.0)).unwrap();
    assert_eq!(layers.visible_order(), vec![1, 2, 3, 4]);
    for id in [10, 20, 1, 2, 3, 4] {
        assert!(
            layers.find(id).unwrap().effective_visible(),
            "图层 {id} 应可见"
        );
    }
    assert_eq!(layers.find(1).unwrap().in_scale(), Some(true));
    assert_eq!(layers.find(10).unwrap().in_scale(), None);

    // 隐藏子组：整棵子树有效不可见，但自身 visible 开关保持；父组其它子图层不受影响。
    layers.set_visible(20, false).unwrap();
    assert!(!layers.find(20).unwrap().effective_visible());
    assert!(!layers.find(1).unwrap().effective_visible());
    assert!(!layers.find(2).unwrap().effective_visible());
    assert!(layers.find(1).unwrap().visible());
    assert!(layers.find(3).unwrap().effective_visible());
    assert_eq!(layers.visible_order(), vec![3, 4]);

    // 隐藏父组：整棵子树不可见，根级底图仍可见。
    layers.set_visible(10, false).unwrap();
    assert!(!layers.find(10).unwrap().effective_visible());
    assert!(!layers.find(3).unwrap().effective_visible());
    assert!(layers.find(4).unwrap().effective_visible());
    assert_eq!(layers.visible_order(), vec![4]);

    // 恢复父组：子组仍处于隐藏状态，其子树仍不可见；父组直接子图层恢复。
    layers.set_visible(10, true).unwrap();
    assert_eq!(layers.visible_order(), vec![3, 4]);
    layers.set_visible(20, true).unwrap();
    assert_eq!(layers.visible_order(), vec![1, 2, 3, 4]);

    // 比例 2500：要素 2 超出自身范围（1000..2000），其余不变。
    layers.apply_scale(Some(2500.0)).unwrap();
    assert_eq!(layers.find(2).unwrap().in_scale(), Some(false));
    assert!(!layers.find(2).unwrap().effective_visible());
    assert!(layers.find(1).unwrap().effective_visible());
    assert_eq!(layers.visible_order(), vec![1, 3, 4]);

    // 边界闭区间：2000 时要素 2 仍可见；纯查询不修改当前标记。
    assert_eq!(
        layers.visible_at_scale(Some(2000.0)).unwrap(),
        vec![1, 2, 3, 4]
    );
    assert_eq!(layers.visible_order(), vec![1, 3, 4]);
    assert_eq!(layers.scale_denominator(), Some(2500.0));

    // 组比例范围（2000..3000）对整棵子树生效；set_scale_range 立即按当前比例（2500）重算。
    layers
        .set_scale_range(10, ScaleRange::between(2000.0, 3000.0).unwrap())
        .unwrap();
    assert!(layers.find(10).unwrap().effective_visible());
    assert_eq!(layers.visible_order(), vec![1, 3, 4]); // 要素 2 仍因自身范围隐藏

    // 比例 1500：父组范围排除（1500 < 2000），整棵子树隐藏，即使子图层自身在范围内。
    layers.apply_scale(Some(1500.0)).unwrap();
    assert!(!layers.find(10).unwrap().effective_visible());
    assert!(!layers.find(1).unwrap().effective_visible());
    assert_eq!(layers.find(1).unwrap().in_scale(), Some(true));
    assert_eq!(layers.visible_order(), vec![4]);

    // 比例 3500：父组范围排除（3500 > 3000）。
    layers.apply_scale(Some(3500.0)).unwrap();
    assert_eq!(layers.visible_order(), vec![4]);

    // 父组边界 2000 可见；要素 1 与要素 2 都在各自边界内。
    layers.apply_scale(Some(2000.0)).unwrap();
    assert_eq!(layers.visible_order(), vec![1, 2, 3, 4]);
    // 父组边界 3000 可见；要素 2 自身超出（> 2000）。
    layers.apply_scale(Some(3000.0)).unwrap();
    assert_eq!(layers.visible_order(), vec![1, 3, 4]);

    // 比例未知：不做比例过滤，所有可见开关打开的叶子都可见。
    layers.apply_scale(None).unwrap();
    assert_eq!(layers.visible_order(), vec![1, 2, 3, 4]);

    // 组比例范围同样约束纯查询。
    assert_eq!(layers.visible_at_scale(Some(1500.0)).unwrap(), vec![4]);
    assert_eq!(
        layers.visible_at_scale(Some(2000.0)).unwrap(),
        vec![1, 2, 3, 4]
    );

    // 设置不存在的图层或非法比例。
    assert!(is_invalid_input(
        layers.set_scale_range(999, ScaleRange::all())
    ));
    assert!(is_invalid_input(layers.set_visible(999, false)));
    assert!(is_invalid_input(layers.visible_at_scale(Some(0.0))));
    assert!(is_invalid_input(layers.apply_scale(Some(-1.0))));
}

#[test]
fn layers_scale_switch_keeps_structure_and_order() {
    let mut layers = sample_scale_layers();
    let base_structure = structure(&layers);
    let base_order = vec![1, 4, 2, 3];
    let base_nodes = layers.node_ids();

    // 初始（比例未知）全部有效可见。
    assert_eq!(layers.visible_order(), base_order);
    assert_eq!(flat_ids(&layers), base_order);

    // 比例 500：f1 低于放大极限、底图未到缩小下限；其余可见。
    let before = layers.clone();
    let changes = layers.apply_scale(Some(500.0)).unwrap();
    assert_eq!(
        changes,
        vec![
            VisibilityChange {
                layer_id: 1,
                visible: false,
            },
            VisibilityChange {
                layer_id: 3,
                visible: false,
            },
        ]
    );
    assert_eq!(layers.visible_order(), vec![4, 2]);
    assert_eq!(
        changes,
        layers_diff_visibility(&before, &layers),
        "返回值应只包含有效可见性变化的叶子图层"
    );

    // 比例 1000：f1 到达放大边界恢复可见；底图仍隐藏。
    let before = layers.clone();
    let changes = layers.apply_scale(Some(1000.0)).unwrap();
    assert_eq!(
        changes,
        vec![VisibilityChange {
            layer_id: 1,
            visible: true,
        }]
    );
    assert_eq!(layers.visible_order(), vec![1, 4, 2]);
    assert_eq!(changes, layers_diff_visibility(&before, &layers));

    // 比例 5000：底图到达缩小边界恢复可见；f1 仍在缩小边界。
    let before = layers.clone();
    let changes = layers.apply_scale(Some(5000.0)).unwrap();
    assert_eq!(
        changes,
        vec![VisibilityChange {
            layer_id: 3,
            visible: true,
        }]
    );
    assert_eq!(layers.visible_order(), vec![1, 4, 2, 3]);
    assert_eq!(changes, layers_diff_visibility(&before, &layers));
    assert_eq!(layers.find(1).unwrap().in_scale(), Some(true));

    // 比例 20000：g1 超过缩小极限 10000，整组隐藏（f1 自身也超出范围，f4 仅因祖先隐藏）。
    let before = layers.clone();
    let changes = layers.apply_scale(Some(20000.0)).unwrap();
    assert_eq!(
        changes,
        vec![
            VisibilityChange {
                layer_id: 1,
                visible: false,
            },
            VisibilityChange {
                layer_id: 4,
                visible: false,
            },
        ]
    );
    assert_eq!(layers.visible_order(), vec![2, 3]);
    assert_eq!(layers.find(1).unwrap().in_scale(), Some(false));
    assert_eq!(layers.find(4).unwrap().in_scale(), Some(true));
    assert_eq!(changes, layers_diff_visibility(&before, &layers));

    // 比例 100000：g1 子树仍隐藏，无新的可见性变化。
    let before = layers.clone();
    let changes = layers.apply_scale(Some(100000.0)).unwrap();
    assert!(changes.is_empty());
    assert_eq!(layers.visible_order(), vec![2, 3]);
    assert_eq!(changes, layers_diff_visibility(&before, &layers));

    // 回到比例未知：g1 子树恢复可见。
    let before = layers.clone();
    let changes = layers.apply_scale(None).unwrap();
    assert_eq!(
        changes,
        vec![
            VisibilityChange {
                layer_id: 1,
                visible: true,
            },
            VisibilityChange {
                layer_id: 4,
                visible: true,
            },
        ]
    );
    assert_eq!(layers.visible_order(), base_order);
    assert_eq!(changes, layers_diff_visibility(&before, &layers));

    // 每一轮切换后：结构、节点顺序、扁平化顺序、展开状态、根顺序全部不变（无闪烁前提）。
    assert_eq!(structure(&layers), base_structure);
    assert_eq!(layers.node_ids(), base_nodes);
    assert_eq!(flat_ids(&layers), base_order);
    assert_eq!(root_ids(&layers), vec![10, 2, 3]);
    assert_eq!(
        layers.find(10).unwrap().scale_range(),
        ScaleRange::new(None, Some(10000.0)).unwrap()
    );
    assert!(!layers.find(20).unwrap().as_group().unwrap().expanded);

    // 逐个比例检查：切换前后结构一致，且与纯查询结果一致，重复应用幂等。
    let baseline = structure(&layers);
    for (scale, expected_visible) in [
        (Some(700.0), vec![4, 2]),
        (Some(1500.0), vec![1, 4, 2]),
        (Some(5000.0), vec![1, 4, 2, 3]),
        (Some(25000.0), vec![2, 3]),
        (None, base_order.clone()),
    ] {
        layers.apply_scale(scale).unwrap();
        assert_eq!(
            structure(&layers),
            baseline,
            "比例 {scale:?} 切换后结构必须不变"
        );
        assert_eq!(
            flat_ids(&layers),
            base_order,
            "比例 {scale:?} 切换后顺序必须不变"
        );
        assert_eq!(layers.visible_order(), expected_visible);
        assert_eq!(layers.visible_at_scale(scale).unwrap(), expected_visible);
        assert!(
            layers.apply_scale(scale).unwrap().is_empty(),
            "同一比例重复应用不应产生变化"
        );
        assert_eq!(structure(&layers), baseline);
    }

    // 非法比例：返回错误且模型（含当前比例与标记）完全不变。
    layers.apply_scale(Some(1234.0)).unwrap();
    let snapshot = layers.clone();
    for bad in [Some(0.0), Some(-10.0), Some(f64::NAN), Some(f64::INFINITY)] {
        assert!(is_invalid_input(layers.apply_scale(bad)));
        assert_eq!(layers, snapshot, "非法比例 {bad:?} 不应修改模型");
    }
    assert_eq!(layers.scale_denominator(), Some(1234.0));
}

/// 计算两个图层树之间有效可见性发生变化的叶子图层（按显示顺序），用于校验 `apply_scale` 返回值。
fn layers_diff_visibility(before: &MapLayers, after: &MapLayers) -> Vec<VisibilityChange> {
    let previous: std::collections::BTreeMap<LayerId, bool> = before
        .flatten()
        .into_iter()
        .map(|layer| (layer.id, layer.effective_visible))
        .collect();
    after
        .flatten()
        .into_iter()
        .filter_map(|layer| {
            let was = previous.get(&layer.id).copied().unwrap_or(false);
            (was != layer.effective_visible).then_some(VisibilityChange {
                layer_id: layer.id,
                visible: layer.effective_visible,
            })
        })
        .collect()
}

#[test]
fn layers_group_expand_collapse() {
    let mut layers = MapLayers::with_roots(vec![
        group(
            10,
            "外层组",
            vec![group(20, "内层组", vec![feature(1, "要素")])],
        )
        .with_expanded(false),
        feature(2, "普通图层"),
    ])
    .expect("合法图层树");

    // 子组默认展开；外层组按构造折叠。
    assert!(!layers.find(10).unwrap().as_group().unwrap().expanded);
    assert!(layers.find(20).unwrap().as_group().unwrap().expanded);

    layers.set_expanded(10, true).unwrap();
    assert!(layers.find(10).unwrap().as_group().unwrap().expanded);
    assert!(!layers.toggle_expanded(10).unwrap());
    assert!(!layers.toggle_expanded(20).unwrap());
    assert!(!layers.find(20).unwrap().as_group().unwrap().expanded);

    // 非组图层与不存在的图层没有展开状态。
    assert!(is_invalid_input(layers.set_expanded(2, false)));
    assert!(is_invalid_input(layers.toggle_expanded(2)));
    assert!(is_invalid_input(layers.set_expanded(999, true)));
    assert!(is_invalid_input(layers.toggle_expanded(999)));

    // 折叠只影响面板展示，不影响有效可见性与扁平化顺序。
    layers.apply_scale(Some(1000.0)).unwrap();
    assert_eq!(layers.visible_order(), vec![1, 2]);
    assert_eq!(flat_ids(&layers), vec![1, 2]);

    // 展开状态参与序列化 round-trip。
    let json = serde_json::to_string(&layers).unwrap();
    assert!(json.contains("\"expanded\":false"));
    let restored: MapLayers = serde_json::from_str(&json).unwrap();
    assert_eq!(restored, layers);
    assert!(!restored.find(20).unwrap().as_group().unwrap().expanded);
}

#[test]
fn layers_flatten_order_and_group_paths() {
    let layers = MapLayers::with_roots(vec![
        group(
            10,
            "甲组",
            vec![
                feature(1, "要素一"),
                group(20, "乙组", vec![feature(2, "要素二"), basemap(3, "底图三")]),
            ],
        )
        .with_visible(false),
        feature(4, "要素四"),
        group(30, "丙组", vec![feature(5, "要素五")]),
    ])
    .expect("合法图层树");

    let flat = layers.flatten();
    // 显示顺序：前序遍历，自上而下。
    assert_eq!(
        flat.iter().map(|layer| layer.id).collect::<Vec<_>>(),
        vec![1, 2, 3, 4, 5]
    );
    // 组本身不出现在扁平化结果中，底图以 Basemap 区分。
    assert_eq!(
        flat.iter().map(|layer| layer.kind).collect::<Vec<_>>(),
        vec![
            LayerKind::Feature,
            LayerKind::Feature,
            LayerKind::Basemap,
            LayerKind::Feature,
            LayerKind::Feature,
        ]
    );
    assert!(flat.iter().all(|layer| layer.kind != LayerKind::Group));
    // 深度与组路径。
    assert_eq!(
        flat.iter().map(|layer| layer.depth).collect::<Vec<_>>(),
        vec![1, 2, 2, 0, 1]
    );
    assert_eq!(flat[0].group_path, vec![10]);
    assert_eq!(flat[1].group_path, vec![10, 20]);
    assert_eq!(flat[2].group_path, vec![10, 20]);
    assert!(flat[3].group_path.is_empty());
    assert_eq!(flat[4].group_path, vec![30]);
    // 名称与底图地址。
    assert_eq!(
        flat.iter()
            .map(|layer| layer.name.as_str())
            .collect::<Vec<_>>(),
        vec!["要素一", "要素二", "底图三", "要素四", "要素五"]
    );
    assert_eq!(layers.find(3).unwrap().as_basemap().unwrap().url, "");
    let basemap_with_url = BasemapLayer::new(9, "街道底图")
        .unwrap()
        .with_url("https://tiles.example/street/{z}/{x}/{y}.png");
    assert_eq!(
        basemap_with_url.url,
        "https://tiles.example/street/{z}/{x}/{y}.png"
    );

    // 甲组不可见：其子树有效不可见，但自身 visible 开关仍为 true；可见顺序过滤掉它们。
    assert_eq!(
        flat.iter()
            .map(|layer| layer.effective_visible)
            .collect::<Vec<_>>(),
        vec![false, false, false, true, true]
    );
    assert!(flat.iter().all(|layer| layer.visible));
    assert_eq!(layers.visible_order(), vec![4, 5]);

    // node_ids 为前序遍历（含组）。
    assert_eq!(layers.node_ids(), vec![10, 1, 20, 2, 3, 4, 30, 5]);
    assert!(layers.contains(20));
    assert!(layers.contains(3));
    assert!(!layers.contains(99));
}

#[test]
fn layers_reorder_up_down_top_bottom_bounds() {
    let mut layers = MapLayers::with_roots(vec![
        feature(1, "一"),
        feature(2, "二"),
        feature(3, "三"),
        group(10, "组", vec![feature(4, "四"), feature(5, "五")]),
    ])
    .expect("合法图层树");

    // 边界：已在最上层/最下层返回 false 且不变。
    assert!(!layers.move_up(1).unwrap());
    assert!(!layers.move_to_top(1).unwrap());
    assert!(!layers.move_down(10).unwrap());
    assert!(!layers.move_to_bottom(10).unwrap());
    assert_eq!(root_ids(&layers), vec![1, 2, 3, 10]);
    // 不存在的图层返回错误。
    for result in [
        layers.move_up(999),
        layers.move_down(999),
        layers.move_to_top(999),
        layers.move_to_bottom(999),
    ] {
        assert!(is_invalid_input(result));
    }

    // 根级：上移/下移。
    assert!(layers.move_down(1).unwrap());
    assert_eq!(root_ids(&layers), vec![2, 1, 3, 10]);
    assert!(layers.move_up(1).unwrap());
    assert_eq!(root_ids(&layers), vec![1, 2, 3, 10]);
    assert!(layers.move_up(3).unwrap());
    assert_eq!(root_ids(&layers), vec![1, 3, 2, 10]);
    assert!(layers.move_down(3).unwrap());
    assert_eq!(root_ids(&layers), vec![1, 2, 3, 10]);

    // 根级：置顶/置底；移动组会带着整棵子树一起移动。
    assert!(layers.move_to_top(3).unwrap());
    assert_eq!(root_ids(&layers), vec![3, 1, 2, 10]);
    assert_eq!(flat_ids(&layers), vec![3, 1, 2, 4, 5]);
    assert!(layers.move_to_bottom(3).unwrap());
    assert_eq!(root_ids(&layers), vec![1, 2, 10, 3]);
    assert_eq!(flat_ids(&layers), vec![1, 2, 4, 5, 3]);
    assert!(layers.move_to_top(10).unwrap());
    assert_eq!(root_ids(&layers), vec![10, 1, 2, 3]);
    assert_eq!(flat_ids(&layers), vec![4, 5, 1, 2, 3]);
    assert!(layers.move_to_bottom(10).unwrap());
    assert_eq!(root_ids(&layers), vec![1, 2, 3, 10]);
    assert_eq!(flat_ids(&layers), vec![1, 2, 3, 4, 5]);

    // 组内：移动只在组内兄弟之间进行，不影响根级顺序；组的折叠/展开不限制排序。
    layers.set_expanded(10, false).unwrap();
    assert!(!layers.move_up(4).unwrap());
    assert!(!layers.move_down(5).unwrap());
    assert!(!layers.move_to_top(4).unwrap());
    assert!(!layers.move_to_bottom(5).unwrap());
    assert!(layers.move_up(5).unwrap());
    assert_eq!(child_ids(&layers, 10), vec![5, 4]);
    assert_eq!(root_ids(&layers), vec![1, 2, 3, 10]);
    assert_eq!(flat_ids(&layers), vec![1, 2, 3, 5, 4]);
    assert!(layers.move_down(5).unwrap());
    assert_eq!(child_ids(&layers, 10), vec![4, 5]);
    assert!(layers.move_to_top(5).unwrap());
    assert_eq!(child_ids(&layers, 10), vec![5, 4]);
    assert!(layers.move_to_bottom(5).unwrap());
    assert_eq!(child_ids(&layers, 10), vec![4, 5]);
    assert!(!layers.find(10).unwrap().as_group().unwrap().expanded);

    // move_to_index：同级任意位置；越界返回错误且不修改。
    layers.move_to_index(3, 0).unwrap();
    assert_eq!(root_ids(&layers), vec![3, 1, 2, 10]);
    layers.move_to_index(3, 3).unwrap();
    assert_eq!(root_ids(&layers), vec![1, 2, 10, 3]);
    let snapshot = layers.clone();
    assert!(is_invalid_input(layers.move_to_index(3, 4)));
    assert!(is_invalid_input(layers.move_to_index(4, 2)));
    assert!(is_invalid_input(layers.move_to_index(999, 0)));
    assert_eq!(layers, snapshot);
    layers.move_to_index(4, 1).unwrap();
    assert_eq!(child_ids(&layers, 10), vec![5, 4]);
    assert_eq!(root_ids(&layers), vec![1, 2, 10, 3]);
    // 移动元素到原索引：无变化。
    layers.move_to_index(4, 1).unwrap();
    assert_eq!(child_ids(&layers, 10), vec![5, 4]);
}
#[test]
fn layers_move_into_group_and_out_with_bounds() {
    let mut layers = MapLayers::with_roots(vec![
        feature(1, "根要素一"),
        group(
            10,
            "甲组",
            vec![
                feature(2, "组要素"),
                group(20, "乙组", vec![feature(3, "深要素")]),
            ],
        ),
        feature(4, "根要素二"),
    ])
    .expect("合法图层树");
    assert_eq!(flat_ids(&layers), vec![1, 2, 3, 4]);

    // 错误路径：移入自身、移入子孙组（成环）、目标不是组、源/目标不存在、索引越界、已在根级。
    let snapshot = layers.clone();
    assert!(is_invalid_input(layers.move_into_group(10, 10, None)));
    assert!(is_invalid_input(layers.move_into_group(10, 20, None)));
    assert!(is_invalid_input(layers.move_into_group(1, 2, None)));
    assert!(is_invalid_input(layers.move_into_group(1, 999, None)));
    assert!(is_invalid_input(layers.move_into_group(999, 10, None)));
    assert!(is_invalid_input(layers.move_into_group(1, 10, Some(3))));
    assert!(is_invalid_input(layers.move_into_group(2, 10, Some(2))));
    assert!(is_invalid_input(layers.move_out_of_group(1, None)));
    assert!(is_invalid_input(layers.move_out_of_group(999, None)));
    assert_eq!(layers, snapshot, "失败的操作不得修改图层树");

    // 移入深层组：索引 0 为组内最上层。
    layers.move_into_group(1, 20, Some(0)).unwrap();
    assert_eq!(root_ids(&layers), vec![10, 4]);
    assert_eq!(child_ids(&layers, 10), vec![2, 20]);
    assert_eq!(child_ids(&layers, 20), vec![1, 3]);
    assert_eq!(flat_ids(&layers), vec![2, 1, 3, 4]);
    assert_eq!(
        layers
            .flatten()
            .into_iter()
            .find(|layer| layer.id == 1)
            .unwrap()
            .group_path,
        vec![10, 20]
    );

    // 移入组后按祖先可见性重算有效可见标记：移入隐藏组立即隐藏。
    layers.set_visible(10, false).unwrap();
    assert_eq!(layers.visible_order(), vec![4]);
    layers.move_into_group(4, 20, None).unwrap(); // None：追加到组内最下层
    assert_eq!(root_ids(&layers), vec![10]);
    assert_eq!(child_ids(&layers, 20), vec![1, 3, 4]);
    assert!(!layers.find(4).unwrap().effective_visible());
    assert_eq!(layers.visible_order(), Vec::<LayerId>::new());

    // 移出组到根级：不再受隐藏组影响，有效可见恢复。
    layers.move_out_of_group(4, Some(0)).unwrap();
    assert_eq!(root_ids(&layers), vec![4, 10]);
    assert!(layers.find(4).unwrap().effective_visible());
    assert_eq!(layers.visible_order(), vec![4]);

    // 不指定索引：追加到根级末尾。
    layers.move_out_of_group(3, None).unwrap();
    assert_eq!(root_ids(&layers), vec![4, 10, 3]);
    assert_eq!(child_ids(&layers, 20), vec![1]);

    // 移出越界索引与"已在根级"：错误且不修改。
    let snapshot = layers.clone();
    assert!(is_invalid_input(layers.move_out_of_group(1, Some(4))));
    assert!(is_invalid_input(layers.move_out_of_group(4, None)));
    assert_eq!(layers, snapshot);

    // 恢复组可见，继续验证同组移动与移动组。
    layers.set_visible(10, true).unwrap();
    assert_eq!(flat_ids(&layers), vec![4, 2, 1, 3]);
    // 把 3 移到组内索引 0。
    layers.move_into_group(3, 10, Some(0)).unwrap();
    assert_eq!(root_ids(&layers), vec![4, 10]);
    assert_eq!(child_ids(&layers, 10), vec![3, 2, 20]);
    assert_eq!(flat_ids(&layers), vec![4, 3, 2, 1]);
    // 把 2 移入乙组（追加）：乙组 [1, 2]。
    layers.move_into_group(2, 20, None).unwrap();
    assert_eq!(child_ids(&layers, 10), vec![3, 20]);
    assert_eq!(child_ids(&layers, 20), vec![1, 2]);
    assert_eq!(flat_ids(&layers), vec![4, 3, 1, 2]);
    // 同组内重排：同父时索引按移除后的列表计算（容量 = 原长度 - 1）。
    layers.move_into_group(1, 20, Some(1)).unwrap();
    assert_eq!(child_ids(&layers, 20), vec![2, 1]);
    let snapshot = layers.clone();
    assert!(is_invalid_input(layers.move_into_group(1, 20, Some(2))));
    assert_eq!(layers, snapshot);
    // 把组移入另一个组（乙组移入甲组索引 0）：整棵子树跟随移动，顺序保持。
    layers.move_into_group(20, 10, Some(0)).unwrap();
    assert_eq!(child_ids(&layers, 10), vec![20, 3]);
    assert_eq!(child_ids(&layers, 20), vec![2, 1]);
    assert_eq!(root_ids(&layers), vec![4, 10]);
    assert_eq!(flat_ids(&layers), vec![4, 2, 1, 3]);
    assert_eq!(
        layers
            .flatten()
            .into_iter()
            .find(|layer| layer.id == 1)
            .unwrap()
            .group_path,
        vec![10, 20]
    );
}

#[test]
fn layers_insert_remove_unique_ids_and_validation() {
    let mut layers = MapLayers::new();
    assert!(layers.roots().is_empty());
    assert_eq!(layers, MapLayers::default());
    assert_eq!(layers.scale_denominator(), None);

    // 构造校验：名称不能为空/纯空白。
    assert!(is_invalid_input(FeatureLayer::new(1, "   ")));
    assert!(is_invalid_input(BasemapLayer::new(1, "")));
    assert!(is_invalid_input(GroupLayer::new(1, " \t ")));

    // 根级插入：指定索引与追加。
    layers.insert_node(feature(1, "一"), None).unwrap();
    layers.push(feature(2, "二")).unwrap();
    layers.insert_node(feature(3, "三"), Some(0)).unwrap();
    assert_eq!(root_ids(&layers), vec![3, 1, 2]);
    let snapshot = layers.clone();
    assert!(is_invalid_input(
        layers.insert_node(feature(4, "四"), Some(4))
    ));
    assert_eq!(layers, snapshot);

    // 重复 ID：根级重复、嵌套子树与现有 ID 重复、子树内部重复、组自身与其子 ID 重复。
    assert!(is_invalid_input(
        layers.insert_node(feature(1, "重复"), None)
    ));
    assert!(is_invalid_input(layers.insert_node(
        group(10, "组", vec![feature(2, "嵌套重复")]),
        None
    )));
    assert!(is_invalid_input(layers.insert_node(
        group(10, "组", vec![feature(10, "自重复")]),
        None
    )));
    assert!(is_invalid_input(layers.insert_node(
        group(10, "组", vec![feature(11, "A"), feature(11, "B")]),
        None
    )));
    assert_eq!(layers, snapshot);

    // 向组插入：目标必须是组、索引不越界、ID 唯一。
    layers.insert_node(group(10, "组", vec![]), None).unwrap();
    layers
        .insert_into_group(10, None, feature(5, "五"))
        .unwrap();
    layers
        .insert_into_group(10, Some(0), feature(6, "六"))
        .unwrap();
    assert_eq!(child_ids(&layers, 10), vec![6, 5]);
    let snapshot = layers.clone();
    assert!(is_invalid_input(layers.insert_into_group(
        1,
        None,
        feature(7, "目标非组")
    )));
    assert!(is_invalid_input(layers.insert_into_group(
        999,
        None,
        feature(7, "目标不存在")
    )));
    assert!(is_invalid_input(layers.insert_into_group(
        10,
        Some(3),
        feature(7, "越界")
    )));
    assert!(is_invalid_input(layers.insert_into_group(
        10,
        None,
        feature(6, "ID 重复")
    )));
    let mut blank_name = feature(0, "占位");
    blank_name.as_feature_mut().unwrap().name = "  ".to_string();
    assert!(is_invalid_input(
        layers.insert_into_group(10, None, blank_name)
    ));
    assert_eq!(layers, snapshot);

    // 新插入节点按当前比例计算有效可见（隐藏组内的新节点立即隐藏）。
    layers.apply_scale(Some(1000.0)).unwrap();
    layers.set_visible(10, false).unwrap();
    layers
        .insert_into_group(10, None, feature(7, "七"))
        .unwrap();
    assert!(!layers.find(7).unwrap().effective_visible());
    layers.set_visible(10, true).unwrap();
    assert!(layers.find(7).unwrap().effective_visible());
    assert_eq!(flat_ids(&layers), vec![3, 1, 2, 6, 5, 7]);

    // with_roots 校验：重复 ID、空名称、子树内部重复都拒绝；合法树自动计算有效可见。
    assert!(is_invalid_input(MapLayers::with_roots(vec![
        feature(1, "一"),
        feature(1, "重复"),
    ])));
    assert!(is_invalid_input(MapLayers::with_roots(vec![group(
        10,
        "组",
        vec![feature(10, "自重复")]
    )])));
    let mut empty_name = feature(1, "一");
    empty_name.as_feature_mut().unwrap().name = "  ".to_string();
    assert!(is_invalid_input(MapLayers::with_roots(vec![empty_name])));
    let built = MapLayers::with_roots(vec![
        group(10, "隐藏组", vec![feature(1, "组内")]).with_visible(false),
        feature(2, "根级"),
    ])
    .expect("合法图层树");
    assert!(!built.find(1).unwrap().effective_visible());
    assert!(built.find(2).unwrap().effective_visible());
    assert_eq!(built.visible_order(), vec![2]);

    // 手动破坏唯一性（经 JSON 注入重复根节点）后 validate 能检出。
    let mut value = serde_json::to_value(&built).unwrap();
    let duplicate_root = value["roots"][0].clone();
    value["roots"].as_array_mut().unwrap().push(duplicate_root);
    let broken: MapLayers = serde_json::from_value(value).expect("结构可反序列化");
    assert!(is_invalid_input(broken.validate()));

    // 移除：叶子与整棵子树，返回被移除节点；不存在返回错误。
    let mut layers = MapLayers::with_roots(vec![
        feature(1, "一"),
        group(10, "组", vec![feature(2, "组内一"), feature(3, "组内二")]),
        basemap(4, "底图"),
    ])
    .unwrap();
    let removed_leaf = layers.remove(2).unwrap();
    assert_eq!(removed_leaf.id(), 2);
    assert!(removed_leaf.as_feature().is_some());
    assert_eq!(child_ids(&layers, 10), vec![3]);
    let removed_group = layers.remove(10).unwrap();
    assert_eq!(removed_group.id(), 10);
    assert_eq!(removed_group.children().len(), 1);
    assert!(!layers.contains(10));
    assert!(!layers.contains(3));
    assert_eq!(root_ids(&layers), vec![1, 4]);
    assert_eq!(flat_ids(&layers), vec![1, 4]);
    assert!(is_invalid_input(layers.remove(10)));
    assert!(is_invalid_input(layers.remove(999)));

    // 移除后同 ID 可重新插入；比例标记保持当前比例。
    let removed = layers.remove(1).unwrap();
    assert_eq!(removed.id(), 1);
    assert_eq!(root_ids(&layers), vec![4]);
    layers.apply_scale(Some(1000.0)).unwrap();
    let mut reinserted = FeatureLayer::new(1, "新一")
        .unwrap()
        .with_scale_range(ScaleRange::new(Some(2000.0), None).unwrap());
    reinserted.selected.insert(42);
    layers
        .insert_node(LayerNode::Feature(reinserted), Some(0))
        .unwrap();
    assert_eq!(root_ids(&layers), vec![1, 4]);
    assert!(!layers.find(1).unwrap().effective_visible()); // 1000 < 2000，按当前比例不可见
    assert_eq!(layers.find(1).unwrap().in_scale(), Some(false));
}

#[test]
fn layers_serialization_roundtrip() {
    let mut layers = sample_scale_layers();
    layers.set_lock(1, LayerLock::CONTENT).unwrap();
    layers.set_lock(10, LayerLock::POSITION).unwrap();
    layers
        .apply_selection(2, SelectionMode::New, &hits(&[7, 8, 9]))
        .unwrap();
    layers
        .set_selection_display(4, SelectionDisplayMode::OnlySelected)
        .unwrap();
    layers.apply_scale(Some(1500.0)).unwrap();

    let json = serde_json::to_string(&layers).expect("序列化图层树");
    // 节点用 kind 标签区分组/要素/底图。
    assert!(json.contains("\"kind\":\"group\""));
    assert!(json.contains("\"kind\":\"feature\""));
    assert!(json.contains("\"kind\":\"basemap\""));
    assert!(json.contains("\"selection_display\":\"only_selected\""));
    assert!(json.contains("\"url\":\"https://tiles.example/{z}/{x}/{y}.png\""));
    assert!(json.contains("\"scale_denominator\":1500.0"));

    let restored: MapLayers = serde_json::from_str(&json).expect("反序列化图层树");
    assert_eq!(restored, layers);
    assert_eq!(restored.scale_denominator(), Some(1500.0));
    assert_eq!(restored.visible_order(), layers.visible_order());
    assert_eq!(restored.flatten(), layers.flatten());
    assert_eq!(restored.find(1).unwrap().lock(), LayerLock::CONTENT);
    assert_eq!(restored.effective_lock(4), Some(LayerLock::POSITION));
    assert_eq!(
        restored.find(2).unwrap().as_feature().unwrap().selected,
        hits(&[7, 8, 9])
    );
    assert!(!restored.find(20).unwrap().as_group().unwrap().expanded);

    // 反序列化后可继续按新比例切换（派生标记被保留并继续更新）。
    let mut restored = restored;
    let changes = restored.apply_scale(Some(6000.0)).unwrap();
    assert_eq!(
        changes,
        vec![
            VisibilityChange {
                layer_id: 1,
                visible: false,
            },
            VisibilityChange {
                layer_id: 3,
                visible: true,
            },
        ]
    );
    assert_eq!(restored.visible_order(), vec![4, 2, 3]);

    // 空树与默认值 round-trip；缺失 roots / scale_denominator 时用默认值。
    let empty = MapLayers::new();
    let empty_json = serde_json::to_string(&empty).unwrap();
    let empty_restored: MapLayers = serde_json::from_str(&empty_json).unwrap();
    assert_eq!(empty_restored, empty);
    let from_partial: MapLayers = serde_json::from_str("{}").expect("缺省字段使用默认值");
    assert_eq!(from_partial, MapLayers::default());
    assert_eq!(from_partial.scale_denominator(), None);

    // 单个节点/扁平条目/变化记录也可序列化 round-trip。
    let node_json = serde_json::to_string(&layers.roots()[0]).unwrap();
    let node_restored: LayerNode = serde_json::from_str(&node_json).unwrap();
    assert_eq!(node_restored, layers.roots()[0]);
    let flat = layers.flatten();
    let flat_restored: Vec<FlatLayer> =
        serde_json::from_str(&serde_json::to_string(&flat).unwrap()).unwrap();
    assert_eq!(flat_restored, flat);
    let change = VisibilityChange {
        layer_id: 1,
        visible: false,
    };
    let change_restored: VisibilityChange =
        serde_json::from_str(&serde_json::to_string(&change).unwrap()).unwrap();
    assert_eq!(change_restored, change);
    // 比例范围与锁定的 JSON 可读形式。
    assert_eq!(
        serde_json::to_value(ScaleRange::between(1000.0, 5000.0).unwrap()).unwrap(),
        serde_json::json!({"min_denominator": 1000.0, "max_denominator": 5000.0})
    );
}

#[test]
fn layers_basemap_and_feature_are_distinguishable() {
    let layers = MapLayers::with_roots(vec![
        group(
            10,
            "底图组",
            vec![
                basemap(1, "影像底图")
                    .with_scale_range(ScaleRange::new(None, Some(2000.0)).unwrap()),
            ],
        ),
        feature(2, "道路"),
        basemap(3, "注记底图").with_visible(false),
    ])
    .unwrap();

    let flat = layers.flatten();
    assert_eq!(
        flat.iter()
            .map(|layer| (layer.id, layer.kind))
            .collect::<Vec<_>>(),
        vec![
            (1, LayerKind::Basemap),
            (2, LayerKind::Feature),
            (3, LayerKind::Basemap)
        ]
    );
    assert_eq!(layers.find(3).unwrap().kind(), LayerKind::Basemap);
    assert_eq!(layers.find(2).unwrap().kind(), LayerKind::Feature);
    assert_eq!(layers.find(10).unwrap().kind(), LayerKind::Group);
    assert_eq!(layers.find(10).unwrap().name(), "底图组");
    assert!(layers.find(10).unwrap().is_group());
    assert!(!layers.find(2).unwrap().is_group());
    assert!(layers.find(3).unwrap().as_feature().is_none());
    assert!(layers.find(3).unwrap().as_basemap().is_some());
    assert!(layers.find(2).unwrap().as_basemap().is_none());
    assert_eq!(layers.find(10).unwrap().children().len(), 1);
    assert!(layers.find(2).unwrap().children().is_empty());

    // 底图不支持选择显示，不参与 feature_display；要素图层支持。
    assert!(is_invalid_input(layers.feature_display(3, 1)));
    assert!(is_invalid_input(layers.feature_display(1, 1)));
    assert_eq!(
        layers.feature_display(2, 1).unwrap(),
        FeatureDisplay::Normal
    );
    // 底图锁定与比例范围照常生效。
    let mut layers = layers;
    layers
        .set_scale_range(1, ScaleRange::new(None, Some(1000.0)).unwrap())
        .unwrap();
    layers.apply_scale(Some(2000.0)).unwrap();
    assert!(!layers.find(1).unwrap().effective_visible()); // 2000 > 1000
    assert!(layers.visible_at_scale(Some(1000.0)).unwrap().contains(&1));
    assert!(is_invalid_input(
        layers.set_selection_display(3, SelectionDisplayMode::Hidden)
    ));
}
