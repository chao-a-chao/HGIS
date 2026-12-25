use std::time::{Duration, Instant};

use hgis_geom::{Extent, GeoArrowType, Geometry, Point};

use super::*;
use crate::error::DataError;
use crate::model::{
    BinaryArray, Bitmap, BooleanArray, Column, CoordBuffer, CoordDim, Feature, FeatureCollection,
    FeatureCollectionBuilder, Field, FieldType, Float64Array, GeometryArray, Int32Array,
    Int64Array, PointArray, Scalar, Schema, StringArray,
};
use crate::provider::{CompareOp, InMemoryProvider, Predicate, ScanFilter};

struct SampleRow {
    fid: i64,
    x: f64,
    y: f64,
    id: i64,
    name: Option<String>,
    category: String,
    score: Option<f64>,
    flag: Option<bool>,
}

fn sample_rows() -> Vec<SampleRow> {
    (0..25)
        .map(|i| SampleRow {
            fid: 100 + i as i64,
            x: i as f64,
            y: (i % 5) as f64,
            id: i as i64,
            name: if i % 5 == 0 {
                None
            } else {
                Some(format!("name-{i:02}"))
            },
            category: if i % 2 == 0 {
                "A".to_string()
            } else {
                "B".to_string()
            },
            score: if i % 7 == 0 {
                None
            } else {
                Some(((i * 7) % 25) as f64 - 5.0)
            },
            flag: if i % 6 == 0 { None } else { Some(i % 2 == 0) },
        })
        .collect()
}

fn sample_schema() -> Schema {
    Schema::new(
        vec![
            Field::new("id", FieldType::Int64),
            Field::new("name", FieldType::Utf8),
            Field::new("category", FieldType::Utf8),
            Field::new("score", FieldType::Float64),
            Field::new("flag", FieldType::Bool),
        ],
        GeoArrowType::Point,
    )
    .expect("样例 Schema")
}

fn sample_collection() -> FeatureCollection {
    let mut builder = FeatureCollectionBuilder::new(sample_schema())
        .expect("构建器")
        .with_fids()
        .with_crs("EPSG:4326");
    for row in sample_rows() {
        let feature = Feature {
            fid: Some(row.fid),
            geometry: Some(Geometry::Point(Point::new(row.x, row.y))),
            attributes: vec![
                Scalar::Int64(row.id),
                row.name.map(Scalar::Utf8).unwrap_or(Scalar::Null),
                Scalar::Utf8(row.category),
                row.score.map(Scalar::Float64).unwrap_or(Scalar::Null),
                row.flag.map(Scalar::Bool).unwrap_or(Scalar::Null),
            ],
        };
        builder.push_feature(&feature).expect("追加要素");
    }
    builder.finish().expect("完成构建")
}

fn sample_table() -> Table {
    Table::from_collection(sample_collection())
}

fn score_of(value: &Scalar) -> Option<f64> {
    match value {
        Scalar::Null => None,
        Scalar::Float64(value) => Some(*value),
        other => panic!("期望 Float64 或 Null，实际 {other:?}"),
    }
}

#[test]
fn table_pagination_columns_and_totals() {
    let table = sample_table();
    assert_eq!(table.len(), 25);
    assert!(!table.is_empty());
    assert_eq!(
        table.column_names(),
        vec!["id", "name", "category", "score", "flag"]
    );
    assert_eq!(table.crs(), Some("EPSG:4326"));
    assert!(table.extent().is_some());
    assert!(table.memory_size() > 0);

    // 默认查询
    let page = table.query(&TableQuery::default()).expect("默认查询");
    assert_eq!(page.page, 0);
    assert_eq!(page.page_size, DEFAULT_PAGE_SIZE);
    assert_eq!(page.rows.len(), 25);
    assert_eq!(page.total_rows, 25);
    assert_eq!(page.page_count, 1);
    assert_eq!(page.offset, 0);
    assert!(!page.has_more);
    assert!(!page.filtered);
    assert!(!page.sorted);
    assert_eq!(page.schema, sample_schema());
    assert_eq!(page.rows[0].fid, Some(100));
    assert_eq!(page.rows[0].row_index, 0);
    assert_eq!(page.rows[0].values[0], Scalar::Int64(0));
    assert_eq!(page.value(0, "name"), Some(&Scalar::Null));
    assert_eq!(page.value(0, "id"), Some(&Scalar::Int64(0)));
    assert_eq!(page.value(0, "不存在"), None);
    assert_eq!(page.value(99, "id"), None);

    // 每页 10 行
    let first = table.page(0, 10).expect("第 0 页");
    assert_eq!(first.rows.len(), 10);
    assert_eq!(first.total_rows, 25);
    assert_eq!(first.page_count, 3);
    assert_eq!(first.offset, 0);
    assert!(first.has_more);
    assert_eq!(
        first
            .rows
            .iter()
            .map(|row| row.row_index)
            .collect::<Vec<_>>(),
        (0..10).collect::<Vec<_>>()
    );
    assert_eq!(first.rows[9].fid, Some(109));

    let second = table.page(1, 10).expect("第 1 页");
    assert_eq!(second.offset, 10);
    assert_eq!(second.rows.len(), 10);
    assert_eq!(second.rows[0].row_index, 10);
    assert_eq!(second.rows[0].fid, Some(110));
    assert!(second.has_more);

    let last = table.page(2, 10).expect("第 2 页");
    assert_eq!(last.offset, 20);
    assert_eq!(last.rows.len(), 5);
    assert_eq!(last.rows[0].row_index, 20);
    assert!(!last.has_more);
    assert_eq!(last.page_count, 3);

    // 超出末页：空页但保留总数
    let beyond = table.page(3, 10).expect("越界页");
    assert!(beyond.is_empty());
    assert_eq!(beyond.offset, 30);
    assert_eq!(beyond.total_rows, 25);
    assert_eq!(beyond.page_count, 3);
    assert!(!beyond.has_more);

    // 整页与尾页边界
    let exact = table.page(0, 25).expect("整页");
    assert_eq!(exact.rows.len(), 25);
    assert_eq!(exact.page_count, 1);
    assert!(!exact.has_more);
    let tail = table.page(1, 24).expect("尾页");
    assert_eq!(tail.rows.len(), 1);
    assert_eq!(tail.page_count, 2);

    // 列裁剪：按请求顺序输出，几何类型与几何字段名保持
    let projected = table
        .query(
            &TableQuery::new()
                .with_columns(["score", "name"])
                .with_page_size(3),
        )
        .expect("列裁剪");
    assert_eq!(
        projected
            .schema
            .fields()
            .iter()
            .map(Field::name)
            .collect::<Vec<_>>(),
        vec!["score", "name"]
    );
    assert_eq!(projected.schema.geometry_type(), GeoArrowType::Point);
    assert_eq!(
        projected.schema.geometry_name(),
        table.schema().geometry_name()
    );
    assert_eq!(projected.rows.len(), 3);
    assert_eq!(projected.rows[0].values.len(), 2);
    assert_eq!(projected.rows[0].values[0], Scalar::Null);
    assert_eq!(projected.rows[0].values[1], Scalar::Null);
    assert_eq!(
        projected.rows[0].get(&projected.schema, "name"),
        Some(&Scalar::Null)
    );
    assert_eq!(
        projected.rows[1].get(&projected.schema, "name"),
        Some(&Scalar::Utf8("name-01".to_string()))
    );
    assert_eq!(projected.rows[0].get(&projected.schema, "id"), None);
    assert_eq!(projected.total_rows, 25);

    // 空列裁剪：仅返回行号与 fid
    let no_columns = table
        .query(&TableQuery::new().with_columns(Vec::<String>::new()))
        .expect("空列裁剪");
    assert!(no_columns.schema.fields().is_empty());
    assert_eq!(no_columns.rows.len(), 25);
    assert!(no_columns.rows.iter().all(|row| row.values.is_empty()));
    assert_eq!(no_columns.rows[24].fid, Some(124));

    // 行定位：源行号与 fid
    let row = table.row_at(3).expect("第 3 行");
    assert_eq!(row.row_index, 3);
    assert_eq!(row.fid, Some(103));
    assert_eq!(row.values.len(), 5);
    assert_eq!(row.values[0], Scalar::Int64(3));
    assert!(table.row_at(25).is_none());
    assert_eq!(table.fid_at(5), Some(105));
    assert_eq!(table.fid_at(25), None);

    // 查询校验
    assert!(matches!(
        table.page(0, 0),
        Err(DataError::InvalidRequest(_))
    ));
    assert!(matches!(
        table.query(&TableQuery::new().with_page(usize::MAX).with_page_size(2)),
        Err(DataError::InvalidRequest(_))
    ));
    assert!(matches!(
        table.query(&TableQuery::new().with_columns(["score", "score"])),
        Err(DataError::InvalidRequest(_))
    ));
    assert!(matches!(
        table.query(&TableQuery::new().with_columns(["missing"])),
        Err(DataError::InvalidColumn(_))
    ));
    assert_eq!(TableQuery::new().offset().expect("偏移"), 0);
    assert_eq!(
        TableQuery::new()
            .with_page(2)
            .with_page_size(10)
            .offset()
            .expect("偏移"),
        20
    );
    assert!(
        TableQuery::new()
            .with_filter(Predicate::eq("id", Scalar::Int64(1)))
            .is_filtered()
    );
    assert!(!TableQuery::new().is_filtered());
}

#[test]
fn table_sorting_asc_desc_nulls_and_multi_key() {
    let table = sample_table();
    let rows = sample_rows();

    // score 升序：空值默认靠后
    let asc = table
        .query(
            &TableQuery::new()
                .with_sort(SortKey::asc("score"))
                .with_page_size(25),
        )
        .expect("升序");
    assert!(asc.sorted);
    assert_eq!(asc.total_rows, 25);
    let scores: Vec<Option<f64>> = asc
        .rows
        .iter()
        .map(|row| score_of(&row.values[3]))
        .collect();
    let valid_count = scores.iter().filter(|score| score.is_some()).count();
    assert_eq!(valid_count, 21);
    assert!(
        scores[..valid_count]
            .windows(2)
            .all(|pair| pair[0] <= pair[1])
    );
    assert!(scores[valid_count..].iter().all(Option::is_none));
    // 空值行对应的源行号恰为 i % 7 == 0 的行
    let null_rows: Vec<usize> = asc.rows[valid_count..]
        .iter()
        .map(|row| row.row_index)
        .collect();
    let mut expected_null_rows: Vec<usize> = (0..25).filter(|i| i % 7 == 0).collect();
    expected_null_rows.sort_unstable();
    assert_eq!(null_rows, expected_null_rows);
    // 排序键与源数据一致
    for row in &asc.rows {
        assert_eq!(row.fid, Some(rows[row.row_index].fid));
    }

    // score 降序：空值仍靠后
    let desc = table
        .query(
            &TableQuery::new()
                .with_sort(SortKey::desc("score"))
                .with_page_size(25),
        )
        .expect("降序");
    let scores: Vec<Option<f64>> = desc
        .rows
        .iter()
        .map(|row| score_of(&row.values[3]))
        .collect();
    assert!(
        scores[..valid_count]
            .windows(2)
            .all(|pair| pair[0] >= pair[1])
    );
    assert!(scores[valid_count..].iter().all(Option::is_none));
    assert_eq!(scores[0], Some(16.0));
    assert_eq!(scores[valid_count - 1], Some(-4.0));

    // nulls_first：无论升降序空值都在最前
    let asc_first = table
        .query(
            &TableQuery::new()
                .with_sort(SortKey::asc("score").nulls_first())
                .with_page_size(25),
        )
        .expect("nulls_first 升序");
    assert!(
        asc_first.rows[..4]
            .iter()
            .all(|row| score_of(&row.values[3]).is_none())
    );
    let first_valid = score_of(&asc_first.rows[4].values[3]).expect("有效值");
    assert_eq!(first_valid, -4.0);
    let desc_first = table
        .query(
            &TableQuery::new()
                .with_sort(SortKey::desc("score").nulls_first())
                .with_page_size(25),
        )
        .expect("nulls_first 降序");
    assert!(
        desc_first.rows[..4]
            .iter()
            .all(|row| score_of(&row.values[3]).is_none())
    );
    assert_eq!(score_of(&desc_first.rows[4].values[3]), Some(16.0));

    // 排序 + 分页：第 1 页是升序结果的 10..20
    let sorted_page = table
        .query(
            &TableQuery::new()
                .with_sort(SortKey::asc("score"))
                .with_page_size(10)
                .with_page(1),
        )
        .expect("排序分页");
    assert_eq!(sorted_page.offset, 10);
    assert_eq!(sorted_page.rows.len(), 10);
    assert_eq!(sorted_page.rows[0].row_index, asc.rows[10].row_index);
    assert_eq!(sorted_page.rows[9].row_index, asc.rows[19].row_index);
    assert!(sorted_page.has_more);

    // 多列排序：category 升序 + score 降序（每组空值靠后）
    let multi = table
        .query(
            &TableQuery::new()
                .with_sorts([SortKey::asc("category"), SortKey::desc("score")])
                .with_page_size(25),
        )
        .expect("多列排序");
    let mut seen_b = false;
    for row in &multi.rows {
        let category = row.values[2].as_str().expect("类别");
        if category == "A" {
            assert!(!seen_b, "A 组应全部位于 B 组之前");
        } else {
            assert_eq!(category, "B");
            seen_b = true;
        }
    }
    assert!(seen_b);
    // 组内 score 降序且空值在末尾
    for category in ["A", "B"] {
        let group: Vec<Option<f64>> = multi
            .rows
            .iter()
            .filter(|row| row.values[2].as_str() == Some(category))
            .map(|row| score_of(&row.values[3]))
            .collect();
        let valid = group.iter().filter(|score| score.is_some()).count();
        assert!(group[..valid].windows(2).all(|pair| pair[0] >= pair[1]));
        assert!(group[valid..].iter().all(Option::is_none));
    }
    let first_a = score_of(&multi.rows[0].values[3]).expect("A 组首个有效分数");
    let expected_a = rows
        .iter()
        .filter(|row| row.category == "A")
        .filter_map(|row| row.score)
        .fold(f64::NEG_INFINITY, f64::max);
    assert_eq!(first_a, expected_a);
    assert_eq!(first_a, 15.0);
    assert_eq!(multi.rows[0].row_index, 10);

    // 稳定兜底：相同键按源行号升序
    let by_category = table
        .query(
            &TableQuery::new()
                .with_sort(SortKey::asc("category"))
                .with_page_size(25),
        )
        .expect("单列类别");
    for pair in by_category.rows.windows(2) {
        let left = &pair[0];
        let right = &pair[1];
        if left.values[2] == right.values[2] {
            assert!(left.row_index < right.row_index);
        }
    }

    // 字符串排序：name 升序 + 空值在前
    let by_name = table
        .query(
            &TableQuery::new()
                .with_sort(SortKey::asc("name").nulls_first())
                .with_page_size(25),
        )
        .expect("字符串排序");
    let names: Vec<Option<&str>> = by_name
        .rows
        .iter()
        .map(|row| row.values[1].as_str())
        .collect();
    assert_eq!(names.iter().filter(|name| name.is_none()).count(), 5);
    assert!(names[..5].iter().all(Option::is_none));
    let valid_names: Vec<&str> = names[5..].iter().map(|name| name.expect("名称")).collect();
    assert!(valid_names.windows(2).all(|pair| pair[0] < pair[1]));
    assert_eq!(valid_names[0], "name-01");
    assert_eq!(valid_names[valid_names.len() - 1], "name-24");

    // 布尔排序：false < true，空值末尾
    let by_flag = table
        .query(
            &TableQuery::new()
                .with_sort(SortKey::asc("flag"))
                .with_page_size(25),
        )
        .expect("布尔排序");
    let flags: Vec<Option<bool>> = by_flag
        .rows
        .iter()
        .map(|row| match row.values[4] {
            Scalar::Null => None,
            Scalar::Bool(value) => Some(value),
            ref other => panic!("期望 Bool 或 Null，实际 {other:?}"),
        })
        .collect();
    let true_count = flags.iter().filter(|flag| **flag == Some(true)).count();
    let false_count = flags.iter().filter(|flag| **flag == Some(false)).count();
    assert_eq!(
        false_count + true_count + flags.iter().filter(|f| f.is_none()).count(),
        25
    );
    assert!(flags[..false_count].iter().all(|flag| *flag == Some(false)));
    assert!(
        flags[false_count..false_count + true_count]
            .iter()
            .all(|flag| *flag == Some(true))
    );
    assert!(
        flags[false_count + true_count..]
            .iter()
            .all(Option::is_none)
    );

    // 排序缓存：相同规格复用，新规格追加，超过上限清空
    assert_eq!(table.sort_cache_entries(), MAX_SORT_CACHE);
    let _ = table
        .query(
            &TableQuery::new()
                .with_sort(SortKey::asc("score"))
                .with_page_size(5),
        )
        .expect("缓存命中");
    assert_eq!(table.sort_cache_entries(), MAX_SORT_CACHE);
    let _ = table
        .query(
            &TableQuery::new()
                .with_sort(SortKey::desc("id"))
                .with_page_size(5),
        )
        .expect("超过上限的新排序规格");
    assert_eq!(table.sort_cache_entries(), 1);
    let _ = table
        .query(
            &TableQuery::new()
                .with_sort(SortKey::asc("id"))
                .with_page_size(5),
        )
        .expect("新排序");
    assert_eq!(table.sort_cache_entries(), 2);
    let identity = table.sorted_indices(&[]).expect("空排序");
    assert_eq!(*identity, (0..25).collect::<Vec<u32>>());
    table.clear_sort_cache();
    assert_eq!(table.sort_cache_entries(), 0);

    // 未知排序字段
    assert!(matches!(
        table.query(&TableQuery::new().with_sort(SortKey::asc("missing"))),
        Err(DataError::InvalidColumn(_))
    ));
    assert!(matches!(
        table.sorted_indices(&[SortKey::desc("missing")]),
        Err(DataError::InvalidColumn(_))
    ));
}

#[test]
fn table_sorting_nan_and_edge_values() {
    let schema = Schema::new(
        vec![Field::new("v", FieldType::Float64)],
        GeoArrowType::Point,
    )
    .expect("Schema");
    let mut builder = FeatureCollectionBuilder::new(schema)
        .expect("构建器")
        .with_fids();
    let values = [
        Some(1.0),
        Some(f64::NAN),
        None,
        Some(-0.0),
        Some(0.0),
        Some(f64::NEG_INFINITY),
        Some(f64::INFINITY),
    ];
    for (index, value) in values.iter().enumerate() {
        builder
            .push(
                Some(&Geometry::Point(Point::new(index as f64, 0.0))),
                &[value.map(Scalar::Float64).unwrap_or(Scalar::Null)],
            )
            .expect("推入");
    }
    let table = Table::from_collection(builder.finish().expect("完成"));
    let asc = table
        .query(
            &TableQuery::new()
                .with_sort(SortKey::asc("v"))
                .with_page_size(10),
        )
        .expect("升序");
    let ordered: Vec<Option<f64>> = asc
        .rows
        .iter()
        .map(|row| score_of(&row.values[0]))
        .collect();
    assert_eq!(ordered.len(), 7);
    assert_eq!(ordered[0], Some(f64::NEG_INFINITY));
    // -0.0 与 0.0 视为相等，按源行号升序（行 3 在行 4 前）
    assert_eq!(ordered[1], Some(0.0));
    assert_eq!(ordered[2], Some(0.0));
    assert_eq!(asc.rows[1].row_index, 3);
    assert_eq!(asc.rows[2].row_index, 4);
    assert_eq!(ordered[3], Some(1.0));
    assert_eq!(ordered[4], Some(f64::INFINITY));
    assert!(ordered[5].is_some_and(f64::is_nan));
    assert_eq!(ordered[6], None);

    let desc = table
        .query(
            &TableQuery::new()
                .with_sort(SortKey::desc("v"))
                .with_page_size(10),
        )
        .expect("降序");
    let ordered: Vec<Option<f64>> = desc
        .rows
        .iter()
        .map(|row| score_of(&row.values[0]))
        .collect();
    // NaN 视为最大，降序排最前；空值仍靠后
    assert!(ordered[0].is_some_and(f64::is_nan));
    assert_eq!(ordered[1], Some(f64::INFINITY));
    assert_eq!(ordered[2], Some(1.0));
    assert_eq!(ordered[3], Some(0.0));
    assert_eq!(ordered[4], Some(0.0));
    assert_eq!(ordered[5], Some(f64::NEG_INFINITY));
    assert_eq!(ordered[6], None);
}

#[test]
fn table_filter_predicate_bbox_and_combined() {
    let table = sample_table();
    let rows = sample_rows();

    // 属性谓词：score >= 10（空值不匹配）
    let predicate = Predicate::ge("score", Scalar::Float64(10.0));
    let filtered = table
        .query(
            &TableQuery::new()
                .with_filter(predicate.clone())
                .with_page_size(25),
        )
        .expect("属性过滤");
    let expected: Vec<usize> = rows
        .iter()
        .enumerate()
        .filter(|(_, row)| row.score.is_some_and(|score| score >= 10.0))
        .map(|(index, _)| index)
        .collect();
    assert!(filtered.filtered);
    assert_eq!(filtered.total_rows as usize, expected.len());
    assert_eq!(
        filtered
            .rows
            .iter()
            .map(|row| row.row_index)
            .collect::<Vec<_>>(),
        expected
    );
    assert!(
        filtered
            .rows
            .iter()
            .all(|row| score_of(&row.values[3]).is_some_and(|score| score >= 10.0))
    );
    // 分页与总数
    let page = table
        .query(
            &TableQuery::new()
                .with_filter(predicate.clone())
                .with_page_size(2)
                .with_page(1),
        )
        .expect("过滤分页");
    assert_eq!(page.total_rows as usize, expected.len());
    assert_eq!(page.page_count, (expected.len() as u64).div_ceil(2));
    assert_eq!(page.offset, 2);
    assert_eq!(
        page.rows
            .iter()
            .map(|row| row.row_index)
            .collect::<Vec<_>>(),
        expected[2..(2 + page.rows.len()).min(expected.len())].to_vec()
    );

    // 空值谓词
    let null_scores = table
        .query(&TableQuery::new().with_filter(Predicate::is_null("score")))
        .expect("IS NULL");
    assert_eq!(null_scores.total_rows, 4);
    assert_eq!(
        null_scores
            .rows
            .iter()
            .map(|row| row.row_index)
            .collect::<Vec<_>>(),
        vec![0, 7, 14, 21]
    );
    let non_null_names = table
        .query(
            &TableQuery::new()
                .with_filter(Predicate::is_not_null("name"))
                .with_page_size(50),
        )
        .expect("IS NOT NULL");
    assert_eq!(non_null_names.total_rows, 20);

    // 组合谓词：score >= 5 且 category = A
    let combined_predicate = Predicate::and([
        Predicate::compare("score", CompareOp::Ge, Scalar::Float64(5.0)),
        Predicate::eq("category", Scalar::Utf8("A".to_string())),
    ]);
    let combined = table
        .query(
            &TableQuery::new()
                .with_filter(combined_predicate)
                .with_page_size(25),
        )
        .expect("组合谓词");
    let expected_combined: Vec<usize> = rows
        .iter()
        .enumerate()
        .filter(|(_, row)| row.category == "A" && row.score.is_some_and(|score| score >= 5.0))
        .map(|(index, _)| index)
        .collect();
    assert_eq!(
        combined
            .rows
            .iter()
            .map(|row| row.row_index)
            .collect::<Vec<_>>(),
        expected_combined
    );

    // 外包框过滤：x∈[0,5], y∈[0,1] → i=0,1,5
    let bbox = Extent::new(0.0, 0.0, 5.0, 1.0).expect("bbox");
    let in_bbox = table
        .query(&TableQuery::new().with_bbox(bbox).with_page_size(25))
        .expect("bbox 过滤");
    assert!(in_bbox.filtered);
    assert_eq!(in_bbox.total_rows, 3);
    assert_eq!(
        in_bbox
            .rows
            .iter()
            .map(|row| row.row_index)
            .collect::<Vec<_>>(),
        vec![0, 1, 5]
    );

    // 完全不相交的 bbox：空结果
    let outside = Extent::new(100.0, 100.0, 200.0, 200.0).expect("外部范围");
    let none = table
        .query(&TableQuery::new().with_bbox(outside))
        .expect("外部 bbox");
    assert!(none.is_empty());
    assert_eq!(none.total_rows, 0);
    assert_eq!(none.page_count, 0);
    assert!(!none.has_more);
    assert!(none.filtered);

    // 谓词 + bbox 组合
    let geometric = Extent::new(0.0, 0.0, 10.0, 2.0).expect("范围");
    let both = table
        .query(
            &TableQuery::new()
                .with_bbox(geometric)
                .with_filter(Predicate::ge("score", Scalar::Float64(0.0)))
                .with_page_size(25),
        )
        .expect("bbox + 谓词");
    let expected_both: Vec<usize> = rows
        .iter()
        .enumerate()
        .filter(|(_, row)| {
            row.x <= 10.0 && row.y <= 2.0 && row.score.is_some_and(|score| score >= 0.0)
        })
        .map(|(index, _)| index)
        .collect();
    assert_eq!(
        both.rows
            .iter()
            .map(|row| row.row_index)
            .collect::<Vec<_>>(),
        expected_both
    );
    assert_eq!(both.total_rows as usize, expected_both.len());

    // 过滤 + 排序 + 列裁剪
    let sorted_filtered = table
        .query(
            &TableQuery::new()
                .with_filter(Predicate::eq("category", Scalar::Utf8("A".to_string())))
                .with_sort(SortKey::desc("score"))
                .with_columns(["id"])
                .with_page_size(4),
        )
        .expect("过滤 + 排序 + 列裁剪");
    let mut expected_cat_a: Vec<(usize, Option<f64>)> = rows
        .iter()
        .enumerate()
        .filter(|(_, row)| row.category == "A")
        .map(|(index, row)| (index, row.score))
        .collect();
    expected_cat_a.sort_by(|left, right| match (left.1, right.1) {
        (Some(a), Some(b)) => b
            .partial_cmp(&a)
            .expect("可比较")
            .then(left.0.cmp(&right.0)),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => left.0.cmp(&right.0),
    });
    assert_eq!(
        sorted_filtered
            .rows
            .iter()
            .map(|row| row.row_index)
            .collect::<Vec<_>>(),
        expected_cat_a[..4]
            .iter()
            .map(|(index, _)| *index)
            .collect::<Vec<_>>()
    );
    assert_eq!(sorted_filtered.total_rows as usize, expected_cat_a.len());
    assert_eq!(sorted_filtered.schema.fields().len(), 1);
    assert_eq!(sorted_filtered.schema.fields()[0].name(), "id");

    // 谓词校验错误（空值比较）
    assert!(matches!(
        table.query(&TableQuery::new().with_filter(Predicate::eq("score", Scalar::Null))),
        Err(DataError::InvalidFilter(_))
    ));
    assert!(matches!(
        table.query(&TableQuery::new().with_filter(Predicate::eq("missing", Scalar::Int64(1)))),
        Err(DataError::InvalidFilter(_))
    ));
}

#[test]
fn table_from_provider_pushdown_and_column_pruning() {
    let provider = InMemoryProvider::new(sample_collection());
    let table = Table::from_provider(&provider).expect("从 Provider 物化");
    assert_eq!(table.len(), 25);
    assert_eq!(table.schema().fields().len(), 5);
    assert_eq!(table.crs(), Some("EPSG:4326"));

    // 下推：谓词 + 列裁剪 + limit
    let filter = ScanFilter::new()
        .with_predicate(Predicate::ge("score", Scalar::Float64(10.0)))
        .with_fields(["score", "name"])
        .with_limit(5);
    let plan = provider.plan(&filter).expect("下推计划");
    assert!(plan.predicate_filter);
    assert!(plan.field_pruning);
    assert_eq!(plan.projected_fields, 2);
    assert_eq!(plan.limit, Some(5));
    let pruned = Table::from_provider_filtered(&provider, &filter).expect("下推物化");
    assert_eq!(
        pruned
            .schema()
            .fields()
            .iter()
            .map(Field::name)
            .collect::<Vec<_>>(),
        vec!["score", "name"]
    );
    assert!(pruned.len() <= 5);
    assert!(!pruned.is_empty());
    let page = pruned
        .query(
            &TableQuery::new()
                .with_sort(SortKey::desc("score"))
                .with_page_size(10),
        )
        .expect("下推表查询");
    assert!(
        page.rows
            .iter()
            .all(|row| score_of(&row.values[0]).is_some_and(|score| score >= 10.0))
    );
    // 未读取的列不在表 Schema 中
    assert!(pruned.schema().field_index("id").is_none());
    assert!(matches!(
        pruned.query(&TableQuery::new().with_columns(["id"])),
        Err(DataError::InvalidColumn(_))
    ));
    // Provider 下推统计：只检查了匹配行所需的源行（不超过全量）
    let stats = provider.last_stats().expect("扫描统计");
    assert!(stats.rows_matched >= stats.rows_emitted);

    // bbox 下推
    let bbox = Extent::new(0.0, 0.0, 5.0, 1.0).expect("bbox");
    let bbox_filter = ScanFilter::new().with_bbox(bbox).with_fields(["id"]);
    let bbox_plan = provider.plan(&bbox_filter).expect("bbox 计划");
    assert!(bbox_plan.bbox_filter);
    assert_eq!(bbox_plan.projected_fields, 1);
    let bbox_table = Table::from_provider_filtered(&provider, &bbox_filter).expect("bbox 物化");
    assert_eq!(bbox_table.len(), 3);
    assert_eq!(bbox_table.schema().fields().len(), 1);
    assert!(bbox_table.schema().field_index("name").is_none());
    assert_eq!(
        bbox_table
            .query(&TableQuery::new().with_page_size(10))
            .expect("查询")
            .rows
            .iter()
            .map(|row| row.values[0].clone())
            .collect::<Vec<_>>(),
        vec![Scalar::Int64(0), Scalar::Int64(1), Scalar::Int64(5)]
    );

    // limit = 0：不读取任何行但保留投影 Schema 与 CRS
    let empty_filter = ScanFilter::new().with_fields(["id"]).with_limit(0);
    let empty_table =
        Table::from_provider_filtered(&provider, &empty_filter).expect("limit 0 物化");
    assert!(empty_table.is_empty());
    assert_eq!(empty_table.column_names(), vec!["id"]);
    assert_eq!(empty_table.crs(), Some("EPSG:4326"));
    let empty_page = empty_table.page(0, 10).expect("空表分页");
    assert_eq!(empty_page.total_rows, 0);
    assert_eq!(empty_page.page_count, 0);

    // 非法过滤条件
    let invalid = ScanFilter::new().with_fields(["missing"]);
    assert!(matches!(
        Table::from_provider_filtered(&provider, &invalid),
        Err(DataError::InvalidColumn(_) | DataError::InvalidFilter(_))
    ));
}

#[test]
fn table_locate_fid_sorted_unsorted_and_missing() {
    let rows = sample_rows();

    // 有序 fid（二分查找路径）
    let sorted_table = sample_table();
    for (index, row) in rows.iter().enumerate() {
        assert_eq!(sorted_table.locate_fid(row.fid), Some(index));
    }
    assert_eq!(sorted_table.locate_fid(99), None);
    assert_eq!(sorted_table.locate_fid(125), None);

    // 乱序 fid（惰性哈希路径）
    let shuffled_values = vec![
        124, 100, 112, 105, 101, 102, 103, 104, 106, 107, 108, 109, 110, 111, 113, 114, 115, 116,
        117, 118, 119, 120, 121, 122, 123,
    ];
    let collection = sample_collection();
    let shuffled = Int64Array::from_values(shuffled_values.clone());
    let collection = collection.with_fids(shuffled).expect("替换 fid");
    let unsorted_table = Table::from_collection(collection);
    for (position, fid) in shuffled_values.iter().enumerate() {
        assert_eq!(unsorted_table.locate_fid(*fid), Some(position), "fid {fid}");
        assert_eq!(unsorted_table.fid_at(position), Some(*fid));
    }
    assert_eq!(unsorted_table.locate_fid(999), None);

    // 无 fid 列：行定位与 fid 返回 None
    let schema = sample_schema();
    let mut builder = FeatureCollectionBuilder::new(schema).expect("构建器");
    for row in rows.iter().take(3) {
        builder
            .push(
                Some(&Geometry::Point(Point::new(row.x, row.y))),
                &[
                    Scalar::Int64(row.id),
                    Scalar::Null,
                    Scalar::Utf8(row.category.clone()),
                    Scalar::Null,
                    Scalar::Null,
                ],
            )
            .expect("推入");
    }
    let table = Table::from_collection(builder.finish().expect("完成"));
    assert_eq!(table.locate_fid(100), None);
    assert_eq!(table.fid_at(0), None);
    let page = table.page(0, 10).expect("分页");
    assert!(page.rows.iter().all(|row| row.fid.is_none()));
    assert_eq!(page.rows[2].row_index, 2);
}

fn performance_table(n: usize) -> Table {
    let schema = Schema::new(
        vec![
            Field::new("id", FieldType::Int64),
            Field::new("bucket", FieldType::Int32),
            Field::new("value", FieldType::Float64),
        ],
        GeoArrowType::Point,
    )
    .expect("Schema");
    let coords = CoordBuffer::new(vec![0.0; n * 2], CoordDim::Xy).expect("坐标缓冲");
    let geometry =
        GeometryArray::Point(PointArray::new(coords, Bitmap::new(n, true)).expect("点数组"));
    let columns = vec![
        Column::Int64(Int64Array::from_values((0..n as i64).collect())),
        Column::Int32(Int32Array::from_values(
            (0..n).map(|index| (index % 100) as i32).collect(),
        )),
        Column::Float64(Float64Array::from_values(
            (0..n)
                .map(|index| (((index * 37) % n) as f64) * 0.25)
                .collect(),
        )),
    ];
    let fids = Int64Array::from_values((0..n as i64).map(|index| index * 2).collect());
    let collection = FeatureCollection::new(schema, geometry, columns)
        .expect("列式集合")
        .with_fids(fids)
        .expect("fid 列");
    Table::from_collection(collection)
}

#[test]
fn table_million_rows_pagination_and_sort_performance() {
    const N: usize = 1_000_000;
    let table = performance_table(N);
    assert_eq!(table.len(), N);

    // 耗时阈值是防退化的兜底，不是微基准：GitHub 共享 macOS runner 上多任务并发时，
    // 百万行排序实测 1.1–1.5s（本地 < 1s），因此留出 5 倍余量避免 CI 抖动误报。
    const PAGE_BUDGET: Duration = Duration::from_millis(500);
    const SORT_BUDGET: Duration = Duration::from_secs(5);

    // 首屏分页（无排序、无过滤）：首屏与深分页均 < 500ms
    let start = Instant::now();
    let first_page = table.page(0, 50).expect("首屏分页");
    let first_elapsed = start.elapsed();
    assert_eq!(first_page.rows.len(), 50);
    assert_eq!(first_page.total_rows, N as u64);
    assert_eq!(first_page.page_count, (N as u64).div_ceil(50));
    assert!(first_page.has_more);
    assert_eq!(first_page.rows[0].row_index, 0);
    assert_eq!(first_page.rows[0].fid, Some(0));
    assert_eq!(first_page.rows[0].values[0], Scalar::Int64(0));
    assert_eq!(first_page.rows[49].row_index, 49);
    assert!(
        first_elapsed < PAGE_BUDGET,
        "百万行首屏分页耗时 {first_elapsed:?} 应 < {PAGE_BUDGET:?}"
    );

    let start = Instant::now();
    let deep_page = table.page(12_345, 50).expect("深分页");
    let deep_elapsed = start.elapsed();
    assert_eq!(deep_page.offset, 617_250);
    assert_eq!(deep_page.rows.len(), 50);
    assert_eq!(deep_page.rows[0].row_index, 617_250);
    assert_eq!(deep_page.rows[0].fid, Some(1_234_500));
    assert_eq!(deep_page.rows[0].values[1], Scalar::Int32(617_250 % 100));
    assert!(
        deep_elapsed < PAGE_BUDGET,
        "百万行深分页耗时 {deep_elapsed:?} 应 < {PAGE_BUDGET:?}"
    );

    // 排序（首次需构建有序键并排序）：< 5s
    let sorted_query = TableQuery::new()
        .with_sort(SortKey::desc("value"))
        .with_page(3)
        .with_page_size(50);
    let start = Instant::now();
    let sorted_page = table.query(&sorted_query).expect("排序分页");
    let sort_elapsed = start.elapsed();
    assert_eq!(sorted_page.total_rows, N as u64);
    assert!(sorted_page.sorted);
    assert_eq!(sorted_page.offset, 150);
    assert_eq!(sorted_page.rows.len(), 50);
    let descendant: Vec<f64> = sorted_page
        .rows
        .iter()
        .map(|row| score_of(&row.values[2]).expect("分数"))
        .collect();
    assert!(descendant.windows(2).all(|pair| pair[0] >= pair[1]));
    assert!(
        sort_elapsed < SORT_BUDGET,
        "百万行排序耗时 {sort_elapsed:?} 应 < {SORT_BUDGET:?}"
    );

    // 缓存命中后的分页：< 500ms
    let start = Instant::now();
    let cached_page = table
        .query(&sorted_query.clone().with_page(0).with_page_size(5))
        .expect("缓存命中分页");
    let cached_elapsed = start.elapsed();
    assert_eq!(cached_page.rows.len(), 5);
    let max_value = ((N - 1) as f64) * 0.25;
    assert_eq!(cached_page.rows[0].values[2], Scalar::Float64(max_value));
    assert!(
        cached_elapsed < PAGE_BUDGET,
        "排序缓存命中分页耗时 {cached_elapsed:?} 应 < {PAGE_BUDGET:?}"
    );
    let last_page = table
        .query(
            &sorted_query
                .clone()
                .with_page((N as u64).div_ceil(50) as usize - 1),
        )
        .expect("末页");
    assert_eq!(
        last_page.rows.last().expect("末行").values[2],
        Scalar::Float64(0.0)
    );
    assert!(!last_page.has_more);

    // 整数列排序快路径：< 5s
    let start = Instant::now();
    let asc_page = table
        .query(
            &TableQuery::new()
                .with_sort(SortKey::asc("id"))
                .with_page_size(10),
        )
        .expect("整数排序");
    let int_sort_elapsed = start.elapsed();
    assert_eq!(asc_page.rows[0].values[0], Scalar::Int64(0));
    assert_eq!(asc_page.rows[9].values[0], Scalar::Int64(9));
    assert!(
        int_sort_elapsed < SORT_BUDGET,
        "百万行整数排序耗时 {int_sort_elapsed:?} 应 < {SORT_BUDGET:?}"
    );
    assert_eq!(table.sort_cache_entries(), 2);
}

// ---------------------------------------------------------------------------
// 边界组合：空表、Binary/布尔排序空值位置、多列混合空值、分页参数校验
// ---------------------------------------------------------------------------

fn empty_table() -> Table {
    let schema = Schema::new(
        vec![
            Field::new("id", FieldType::Int64),
            Field::new("name", FieldType::Utf8),
        ],
        GeoArrowType::Point,
    )
    .expect("空表 Schema");
    let collection = FeatureCollection::new(
        schema,
        GeometryArray::from_optional_geometries(GeoArrowType::Point, std::iter::empty())
            .expect("空几何"),
        vec![
            Column::Int64(Int64Array::from_values(Vec::new())),
            Column::Utf8(StringArray::from_strings(std::iter::empty::<Option<&str>>())),
        ],
    )
    .expect("空要素集合");
    Table::from_collection(collection)
}

fn binary_scalar_of(value: &Scalar) -> Option<&[u8]> {
    match value {
        Scalar::Null => None,
        Scalar::Binary(bytes) => Some(bytes.as_slice()),
        other => panic!("期望 Binary 或 Null，实际 {other:?}"),
    }
}

fn bool_scalar_of(value: &Scalar) -> Option<bool> {
    match value {
        Scalar::Null => None,
        Scalar::Bool(value) => Some(*value),
        other => panic!("期望 Bool 或 Null，实际 {other:?}"),
    }
}

#[test]
fn table_empty_query_and_pagination_do_not_panic() {
    let table = empty_table();
    assert_eq!(table.len(), 0);
    assert!(table.is_empty());

    // 默认查询
    let page = table.query(&TableQuery::default()).expect("空表默认查询");
    assert_eq!(page.total_rows, 0);
    assert_eq!(page.page_count, 0);
    assert!(page.rows.is_empty());
    assert!(page.is_empty());
    assert_eq!(page.offset, 0);
    assert!(!page.has_more);
    assert_eq!(page.page, 0);
    assert_eq!(page.page_size, DEFAULT_PAGE_SIZE);

    // 任意页号、任意页大小都不 panic，且保持 total_rows=0 / page_count=0
    for (page_index, page_size) in [(5usize, 10usize), (0, 1), (0, 100), (usize::MAX, 1)] {
        let page = table
            .page(page_index, page_size)
            .unwrap_or_else(|e| panic!("空表 page({page_index}, {page_size}) 不应报错: {e}"));
        assert_eq!(page.total_rows, 0);
        assert_eq!(page.page_count, 0);
        assert!(page.rows.is_empty());
        assert!(!page.has_more);
        assert_eq!(page.offset, page_index * page_size);
    }

    // 排序 / 过滤后的空表
    let sorted = table
        .query(
            &TableQuery::new()
                .with_sort(SortKey::asc("id"))
                .with_page(3)
                .with_page_size(2),
        )
        .expect("空表排序查询");
    assert!(sorted.sorted);
    assert_eq!(sorted.total_rows, 0);
    assert_eq!(sorted.page_count, 0);
    assert!(sorted.rows.is_empty());
    assert!(!sorted.has_more);

    let filtered = table
        .query(
            &TableQuery::new()
                .with_filter(Predicate::compare("id", CompareOp::Ge, Scalar::Int64(0)))
                .with_page(2)
                .with_page_size(5),
        )
        .expect("空表过滤查询");
    assert!(filtered.filtered);
    assert_eq!(filtered.total_rows, 0);
    assert_eq!(filtered.page_count, 0);
    assert!(filtered.rows.is_empty());

    // 排序缓存仍可正常工作
    let _ = table
        .sorted_indices(&[SortKey::asc("id")])
        .expect("空表排序索引");
    assert_eq!(table.sort_cache_entries(), 1);
}

#[test]
fn table_binary_sort_asc_desc_and_nulls() {
    // 原始行号: 0=null, 1="b", 2="ab", 3=null, 4="a", 5="a", 6="aa", 7=""
    let schema = Schema::new(
        vec![Field::new("data", FieldType::Binary)],
        GeoArrowType::Point,
    )
    .expect("Binary Schema");
    let collection = FeatureCollection::new(
        schema,
        GeometryArray::from_optional_geometries(
            GeoArrowType::Point,
            (0..8).map(|i| Some(Geometry::Point(Point::new(i as f64, 0.0)))),
        )
        .expect("几何"),
        vec![Column::Binary(BinaryArray::from_bytes([
            None,
            Some(b"b".as_slice()),
            Some(b"ab".as_slice()),
            None,
            Some(b"a".as_slice()),
            Some(b"a".as_slice()),
            Some(b"aa".as_slice()),
            Some(b"".as_slice()),
        ]))],
    )
    .expect("Binary 要素集合");
    let table = Table::from_collection(collection);

    let order = |query: TableQuery| -> Vec<Option<Vec<u8>>> {
        let page = table.query(&query.with_page_size(10)).expect("Binary 排序");
        assert_eq!(page.total_rows, 8);
        page.rows
            .iter()
            .map(|row| binary_scalar_of(&row.values[0]).map(<[u8]>::to_vec))
            .collect()
    };
    let bytes = |s: &str| Some(s.as_bytes().to_vec());

    // 升序 + 空值默认靠后："" < "a"(按源行号 4 在 5 前) < "aa" < "ab" < "b"
    let asc = order(TableQuery::new().with_sort(SortKey::asc("data")));
    assert_eq!(
        asc,
        vec![
            bytes(""),
            bytes("a"),
            bytes("a"),
            bytes("aa"),
            bytes("ab"),
            bytes("b"),
            None,
            None
        ]
    );
    let asc_rows: Vec<usize> = table
        .query(
            &TableQuery::new()
                .with_sort(SortKey::asc("data"))
                .with_page_size(10),
        )
        .expect("升序")
        .rows
        .iter()
        .map(|row| row.row_index)
        .collect();
    assert_eq!(asc_rows, vec![7, 4, 5, 6, 2, 1, 0, 3]);

    // 升序 + nulls_first：空值在最前（源行号升序）
    let asc_first = order(TableQuery::new().with_sort(SortKey::asc("data").nulls_first()));
    assert_eq!(
        asc_first,
        vec![
            None,
            None,
            bytes(""),
            bytes("a"),
            bytes("a"),
            bytes("aa"),
            bytes("ab"),
            bytes("b")
        ]
    );

    // 降序 + 空值默认靠后："b" > "ab" > "aa" > "a" > ""
    let desc = order(TableQuery::new().with_sort(SortKey::desc("data")));
    assert_eq!(
        desc,
        vec![
            bytes("b"),
            bytes("ab"),
            bytes("aa"),
            bytes("a"),
            bytes("a"),
            bytes(""),
            None,
            None
        ]
    );

    // 降序 + nulls_first：空值仍在最前，有效值降序
    let desc_first = order(TableQuery::new().with_sort(SortKey::desc("data").nulls_first()));
    assert_eq!(
        desc_first,
        vec![
            None,
            None,
            bytes("b"),
            bytes("ab"),
            bytes("aa"),
            bytes("a"),
            bytes("a"),
            bytes("")
        ]
    );

    // 降序且 nulls_last 显式指定：与默认降序一致
    let desc_last = order(TableQuery::new().with_sort(SortKey::desc("data").nulls_last()));
    assert_eq!(desc_last, desc);
}

#[test]
fn table_bool_sort_nulls_first_and_last_all_directions() {
    // 原始行号: 0=true, 1=null, 2=false, 3=true, 4=null, 5=false
    let schema = Schema::new(
        vec![Field::new("flag", FieldType::Bool)],
        GeoArrowType::Point,
    )
    .expect("Bool Schema");
    let collection = FeatureCollection::new(
        schema,
        GeometryArray::from_optional_geometries(
            GeoArrowType::Point,
            (0..6).map(|i| Some(Geometry::Point(Point::new(i as f64, 0.0)))),
        )
        .expect("几何"),
        vec![Column::Bool(
            BooleanArray::new(
                Bitmap::from_bools(&[true, false, false, true, false, false]),
                Bitmap::from_bools(&[true, false, true, true, false, true]),
            )
            .expect("布尔数组"),
        )],
    )
    .expect("Bool 要素集合");
    let table = Table::from_collection(collection);

    let ordered = |key: SortKey| -> (Vec<Option<bool>>, Vec<usize>) {
        let page = table
            .query(&TableQuery::new().with_sort(key).with_page_size(10))
            .expect("布尔排序");
        assert_eq!(page.total_rows, 6);
        (
            page.rows
                .iter()
                .map(|row| bool_scalar_of(&row.values[0]))
                .collect(),
            page.rows.iter().map(|row| row.row_index).collect(),
        )
    };

    // 升序：false(2,5) → true(0,3) → null(1,4)
    let (values, rows) = ordered(SortKey::asc("flag"));
    assert_eq!(
        values,
        vec![Some(false), Some(false), Some(true), Some(true), None, None]
    );
    assert_eq!(rows, vec![2, 5, 0, 3, 1, 4]);

    // 升序 + nulls_first：null(1,4) → false(2,5) → true(0,3)
    let (values, rows) = ordered(SortKey::asc("flag").nulls_first());
    assert_eq!(
        values,
        vec![None, None, Some(false), Some(false), Some(true), Some(true)]
    );
    assert_eq!(rows, vec![1, 4, 2, 5, 0, 3]);

    // 升序 + nulls_last：与默认升序一致
    let (values, rows) = ordered(SortKey::asc("flag").nulls_last());
    assert_eq!(
        values,
        vec![Some(false), Some(false), Some(true), Some(true), None, None]
    );
    assert_eq!(rows, vec![2, 5, 0, 3, 1, 4]);

    // 降序：true(0,3) → false(2,5) → null(1,4)
    let (values, rows) = ordered(SortKey::desc("flag"));
    assert_eq!(
        values,
        vec![Some(true), Some(true), Some(false), Some(false), None, None]
    );
    assert_eq!(rows, vec![0, 3, 2, 5, 1, 4]);

    // 降序 + nulls_first：null(1,4) → true(0,3) → false(2,5)
    let (values, rows) = ordered(SortKey::desc("flag").nulls_first());
    assert_eq!(
        values,
        vec![None, None, Some(true), Some(true), Some(false), Some(false)]
    );
    assert_eq!(rows, vec![1, 4, 0, 3, 2, 5]);

    // 降序 + nulls_last：与默认降序一致
    let (values, rows) = ordered(SortKey::desc("flag").nulls_last());
    assert_eq!(
        values,
        vec![Some(true), Some(true), Some(false), Some(false), None, None]
    );
    assert_eq!(rows, vec![0, 3, 2, 5, 1, 4]);
}

#[test]
fn table_multi_column_sort_with_mixed_nulls() {
    // 列：flag(Bool) + data(Binary) + score(Float64)
    // 行号: 0: (true,  "b",  1.0)
    //       1: (true,  "a",  null)
    //       2: (false, "b",  2.0)
    //       3: (null,  "a",  0.5)
    //       4: (true,  null, 3.0)
    //       5: (false, "a",  null)
    //       6: (false, null, 1.5)
    //       7: (null,  null, null)
    let schema = Schema::new(
        vec![
            Field::new("flag", FieldType::Bool),
            Field::new("data", FieldType::Binary),
            Field::new("score", FieldType::Float64),
        ],
        GeoArrowType::Point,
    )
    .expect("混合 Schema");
    let collection = FeatureCollection::new(
        schema,
        GeometryArray::from_optional_geometries(
            GeoArrowType::Point,
            (0..8).map(|i| Some(Geometry::Point(Point::new(i as f64, 0.0)))),
        )
        .expect("几何"),
        vec![
            Column::Bool(
                BooleanArray::new(
                    Bitmap::from_bools(&[true, true, false, false, true, false, false, false]),
                    Bitmap::from_bools(&[true, true, true, false, true, true, true, false]),
                )
                .expect("布尔列"),
            ),
            Column::Binary(BinaryArray::from_bytes([
                Some(b"b".as_slice()),
                Some(b"a".as_slice()),
                Some(b"b".as_slice()),
                Some(b"a".as_slice()),
                None,
                Some(b"a".as_slice()),
                None,
                None,
            ])),
            Column::Float64(
                Float64Array::new(
                    vec![1.0, 0.0, 2.0, 0.5, 3.0, 0.0, 1.5, 0.0],
                    Bitmap::from_bools(&[true, false, true, true, true, false, true, false]),
                )
                .expect("浮点列"),
            ),
        ],
    )
    .expect("混合要素集合");
    let table = Table::from_collection(collection);

    // 三列排序：flag 升序（nulls_last）→ data 升序（nulls_last）→ score 降序（nulls_first）
    let query = TableQuery::new().with_sorts([
        SortKey::asc("flag").nulls_last(),
        SortKey::asc("data").nulls_last(),
        SortKey::desc("score").nulls_first(),
    ]);
    let page = table
        .query(&query.with_page_size(10))
        .expect("混合多列排序");
    assert!(page.sorted);
    assert_eq!(page.total_rows, 8);
    let rows: Vec<usize> = page.rows.iter().map(|row| row.row_index).collect();

    // 期望顺序推导：
    // 1) flag=false 组（nulls_last）：行 2(data=b,score=2)、5(data=a,score=null)、6(data=null,score=1.5)
    //    data 升序 nulls_last → a(5) < b(2) < null(6)
    // 2) flag=true 组：行 0(data=b,1)、1(data=a,null)、4(data=null,3)
    //    data 升序 nulls_last → a(1) < b(0) < null(4)
    // 3) flag=null 组（nulls_last）：行 3(data=a,0.5)、7(data=null,null)
    //    data 升序 nulls_last → a(3) < null(7)
    assert_eq!(rows, vec![5, 2, 6, 1, 0, 4, 3, 7]);

    // 在 flag + data 组内再验证 score 降序 nulls_first：
    // 追加第四个键无意义（score 已唯一），改为把 score 放到第二位验证方向与空值位置
    let score_second = TableQuery::new().with_sorts([
        SortKey::asc("flag").nulls_last(),
        SortKey::desc("score").nulls_first(),
    ]);
    let page = table
        .query(&score_second.with_page_size(10))
        .expect("flag + score 排序");
    let rows: Vec<usize> = page.rows.iter().map(|row| row.row_index).collect();
    // flag=false 组：score null(5) → 2.0(2) → 1.5(6)
    // flag=true 组：score null(1) → 3.0(4) → 1.0(0)
    // flag=null 组：score 降序 nulls_first → null(7) → 0.5(3)
    assert_eq!(rows, vec![5, 2, 6, 1, 4, 0, 7, 3]);

    // 默认空值靠后（nulls_last 默认）且 flag 降序：true → false → null
    let desc_flag =
        TableQuery::new().with_sorts([SortKey::desc("flag"), SortKey::asc("data").nulls_first()]);
    let page = table
        .query(&desc_flag.with_page_size(10))
        .expect("flag 降序排序");
    let rows: Vec<usize> = page.rows.iter().map(|row| row.row_index).collect();
    // true 组 data nulls_first：null(4) → a(1) → b(0)
    // false 组 data nulls_first：null(6) → a(5) → b(2)
    // null 组 data nulls_first：null(7) → a(3)
    assert_eq!(rows, vec![4, 1, 0, 6, 5, 2, 7, 3]);
}

#[test]
fn table_query_offset_rejects_zero_page_size_and_overflow() {
    // page_size = 0：即使 page = 0 也返回 InvalidRequest
    let zero = TableQuery::new().with_page(0).with_page_size(0);
    assert_eq!(zero.page_size(), 0);
    assert_eq!(
        zero.offset(),
        Err(DataError::InvalidRequest("每页行数必须大于 0".to_string()))
    );
    assert!(matches!(
        TableQuery::new().with_page(3).with_page_size(0).offset(),
        Err(DataError::InvalidRequest(_))
    ));

    // 乘法溢出：usize::MAX * 2 溢出
    let overflow = TableQuery::new().with_page(usize::MAX).with_page_size(2);
    assert!(matches!(
        overflow.offset(),
        Err(DataError::InvalidRequest(_))
    ));
    // 另一种溢出形态：page = usize::MAX / 2 + 1, page_size = 2
    let half = TableQuery::new()
        .with_page(usize::MAX / 2 + 1)
        .with_page_size(2);
    assert!(matches!(half.offset(), Err(DataError::InvalidRequest(_))));
    // 不溢出的边界：page * page_size == usize::MAX 允许
    let exact = TableQuery::new()
        .with_page(usize::MAX / 2)
        .with_page_size(2);
    assert_eq!(exact.offset(), Ok(usize::MAX - 1));
    // 正常偏移
    assert_eq!(
        TableQuery::new().with_page(3).with_page_size(10).offset(),
        Ok(30)
    );
}

#[test]
fn table_page_rejects_invalid_pagination_arguments() {
    let table = sample_table();

    // page_size = 0 报错
    assert_eq!(
        table.page(0, 0),
        Err(DataError::InvalidRequest("每页行数必须大于 0".to_string()))
    );
    assert!(matches!(
        table.page(5, 0),
        Err(DataError::InvalidRequest(_))
    ));
    assert!(matches!(
        table.query(&TableQuery::new().with_page(1).with_page_size(0)),
        Err(DataError::InvalidRequest(_))
    ));

    // Table::page(usize::MAX, 2) 偏移溢出报错（不 panic、不越界）
    assert!(matches!(
        table.page(usize::MAX, 2),
        Err(DataError::InvalidRequest(_))
    ));
    assert!(matches!(
        table.page(usize::MAX, usize::MAX),
        Err(DataError::InvalidRequest(_))
    ));
    assert!(matches!(
        table.query(
            &TableQuery::new()
                .with_sort(SortKey::asc("id"))
                .with_page(usize::MAX)
                .with_page_size(2)
        ),
        Err(DataError::InvalidRequest(_))
    ));

    // 不溢出但超出末页：返回空页，不报错
    let beyond = table
        .page(usize::MAX, 1)
        .expect("不溢出的超大页号应返回空页");
    assert!(beyond.is_empty());
    assert_eq!(beyond.total_rows, 25);
    // page_count 只取决于 total_rows 与 page_size（25 行、每页 1 行 → 25 页）
    assert_eq!(beyond.page_count, 25);
    assert!(!beyond.has_more);
    assert_eq!(beyond.offset, usize::MAX);

    // 正常边界：page = 1, page_size = 25 → offset 25 恰好等于行数 → 空页
    let exact_end = table.page(1, 25).expect("恰好等于行数");
    assert!(exact_end.is_empty());
    assert_eq!(exact_end.offset, 25);
    assert_eq!(exact_end.total_rows, 25);
    assert!(!exact_end.has_more);
}
