//! T1005 定义查询与 where 解析器验收测试。
//!
//! 覆盖：50 条 ArcMap 风格表达式样例、过滤执行、三值空值语义、错误行号列号定位。

mod where_clause_acceptance {
    use hgis_data::model::{
        FeatureCollection, FeatureCollectionBuilder, Field, FieldType, Scalar, Schema,
    };
    use hgis_data::where_clause::{
        BinaryOp, SqlBool, WhereClause, WhereClauseError, filter_collection, parse_where_clause,
    };
    use hgis_geom::{GeoArrowType, Geometry, Point};

    fn schema() -> Schema {
        Schema::new(
            vec![
                Field::new("id", FieldType::Int64),
                Field::new("name", FieldType::Utf8),
                Field::new("city", FieldType::Utf8),
                Field::new("score", FieldType::Float64),
                Field::new("age", FieldType::Int64),
                Field::new("active", FieldType::Bool),
                Field::new("born", FieldType::Utf8),
                Field::new("tag", FieldType::Utf8),
                Field::new("note", FieldType::Utf8),
            ],
            GeoArrowType::Point,
        )
        .unwrap()
    }

    fn text(value: &str) -> Scalar {
        Scalar::Utf8(value.to_string())
    }

    fn collection() -> FeatureCollection {
        let mut builder = FeatureCollectionBuilder::new(schema()).unwrap().with_fids();
        let rows = [
            (
                1,
                text("Alice"),
                "Beijing",
                Scalar::Float64(95.5),
                Scalar::Int64(30),
                true,
                text("1990-01-15"),
                text("A"),
                text("50%"),
            ),
            (
                2,
                text("bob"),
                "Shanghai",
                Scalar::Float64(72.0),
                Scalar::Int64(25),
                false,
                text("1995-06-20"),
                text("B"),
                text("50x"),
            ),
            (
                3,
                text("Carol"),
                "Guangzhou",
                Scalar::Float64(88.0),
                Scalar::Int64(42),
                true,
                text("1980-11-05"),
                text("A"),
                Scalar::Null,
            ),
            (
                4,
                text("dave"),
                "Shenzhen",
                Scalar::Float64(64.5),
                Scalar::Int64(35),
                true,
                text("1988-03-30"),
                text("C"),
                Scalar::Null,
            ),
            (
                5,
                Scalar::Null,
                "Beijing",
                Scalar::Float64(91.0),
                Scalar::Null,
                false,
                Scalar::Null,
                Scalar::Null,
                Scalar::Null,
            ),
            (
                6,
                text("Frank"),
                "Shanghai",
                Scalar::Null,
                Scalar::Int64(28),
                true,
                text("1996-02-29"),
                text("B"),
                Scalar::Null,
            ),
            (
                7,
                text("grace"),
                "Chengdu",
                Scalar::Float64(79.0),
                Scalar::Int64(51),
                false,
                text("1974-07-04"),
                text("A"),
                Scalar::Null,
            ),
            (
                8,
                text("Heidi"),
                "Beijing",
                Scalar::Float64(85.0),
                Scalar::Int64(33),
                true,
                text("1992-12-25"),
                text("C"),
                Scalar::Null,
            ),
        ];
        for (id, name, city, score, age, active, born, tag, note) in rows {
            builder
                .push(
                    Some(&Geometry::Point(Point::new(id as f64, 0.0))),
                    &[
                        Scalar::Int64(id),
                        name,
                        text(city),
                        score,
                        age,
                        Scalar::Bool(active),
                        born,
                        tag,
                        note,
                    ],
                )
                .unwrap();
        }
        builder.finish().unwrap()
    }

    fn matching_ids(expression: &str) -> Vec<i64> {
        let collection = collection();
        let clause = parse_where_clause(expression)
            .unwrap_or_else(|err| panic!("表达式解析失败: {expression}\n{err}"));
        let compiled = clause
            .compile(collection.schema())
            .unwrap_or_else(|err| panic!("表达式校验失败: {expression}\n{err}"));
        let mut ids = Vec::new();
        for row in collection.rows() {
            if compiled.matches_row(&row) {
                ids.push(row.get("id").unwrap().as_i64().unwrap());
            }
        }
        let filtered = filter_collection(&collection, &clause)
            .unwrap_or_else(|err| panic!("过滤失败: {expression}\n{err}"));
        let mut filtered_ids = Vec::new();
        for row in filtered.rows() {
            filtered_ids.push(row.get("id").unwrap().as_i64().unwrap());
        }
        assert_eq!(
            ids, filtered_ids,
            "matches_row 与 filter_collection 不一致: {expression}"
        );
        ids
    }

    /// 50+ 条 ArcMap 风格表达式样例（字段、逻辑、LIKE/IN/BETWEEN/IS NULL、函数、日期、空值）。
    #[test]
    fn where_clause_50_expression_samples() {
        let samples: &[(&str, &[i64])] = &[
            // 字段引用、比较运算符
            (r#""id" = 1"#, &[1]),
            (r#"[id] = 2"#, &[2]),
            ("id = 4", &[4]),
            (r#""name" = 'Alice'"#, &[1]),
            (r#""name" <> 'Alice'"#, &[2, 3, 4, 6, 7, 8]),
            (r#""name" != 'bob'"#, &[1, 3, 4, 6, 7, 8]),
            (r#""id" < 3"#, &[1, 2]),
            (r#""id" <= 2"#, &[1, 2]),
            (r#""id" > 6"#, &[7, 8]),
            (r#""id" >= 7"#, &[7, 8]),
            // 逻辑运算与括号、NOT
            (r#""score" > 80 AND "age" < 40"#, &[1, 8]),
            (r#""score" > 90 OR "city" = 'Chengdu'"#, &[1, 5, 7]),
            (r#"NOT "active" = TRUE"#, &[2, 5, 7]),
            (r#"NOT "active""#, &[2, 5, 7]),
            (r#"("id" <= 2 OR "id" >= 7) AND "active" = TRUE"#, &[1, 8]),
            (r#"NOT ("city" = 'Beijing')"#, &[2, 3, 4, 6, 7]),
            // LIKE / NOT LIKE / ESCAPE
            (r#""name" LIKE 'A%'"#, &[1]),
            (r#""name" LIKE '_ob'"#, &[2]),
            (r#""name" LIKE '%e'"#, &[1, 4, 7]),
            (r#""name" NOT LIKE 'A%'"#, &[2, 3, 4, 6, 7, 8]),
            (r#""note" LIKE '50!%' ESCAPE '!'"#, &[1]),
            (r#"LOWER("name") LIKE 'a%'"#, &[1]),
            // IN / NOT IN / BETWEEN / NOT BETWEEN
            (r#""id" IN (1, 3, 5)"#, &[1, 3, 5]),
            (r#""name" IN ('Alice', 'Grace', 'nobody')"#, &[1]),
            (r#""id" NOT IN (1, 2, 3, 4, 5)"#, &[6, 7, 8]),
            (r#""age" BETWEEN 25 AND 33"#, &[1, 2, 6, 8]),
            (r#""age" NOT BETWEEN 25 AND 33"#, &[3, 4, 7]),
            (r#""score" BETWEEN 80.0 AND 90.0"#, &[3, 8]),
            // IS NULL / IS NOT NULL 与三值空值语义
            (r#""name" IS NULL"#, &[5]),
            (r#""name" IS NOT NULL"#, &[1, 2, 3, 4, 6, 7, 8]),
            (r#""score" IS NULL"#, &[6]),
            (r#""born" IS NULL AND "city" = 'Beijing'"#, &[5]),
            (r#""name" = NULL"#, &[]),
            (r#""name" IN ('Alice', NULL)"#, &[1]),
            (r#""id" NOT IN (1, NULL)"#, &[]),
            (r#""age" BETWEEN 20 AND NULL"#, &[]),
            // 字符串函数
            (r#"UPPER("name") = 'ALICE'"#, &[1]),
            (r#"LOWER("name") = 'grace'"#, &[7]),
            (r#"TRIM('  Alice  ') = "name""#, &[1]),
            (r#"LENGTH("name") = 5"#, &[1, 3, 6, 7, 8]),
            (r#"LEN("name") = 3"#, &[2]),
            (r#"LEFT("name", 2) = 'Al'"#, &[1]),
            (r#"RIGHT("name", 3) = 'ice'"#, &[1]),
            (r#"SUBSTRING("name", 2, 3) = 'lic'"#, &[1]),
            (
                r#"SUBSTR('abcdef', 2, 3) = 'bcd'"#,
                &[1, 2, 3, 4, 5, 6, 7, 8],
            ),
            (r#"MID('abcdef', 3, 2) = 'cd'"#, &[1, 2, 3, 4, 5, 6, 7, 8]),
            (r#"REPLACE("city", 'Bei', 'Pe') = 'Pejing'"#, &[1, 5, 8]),
            (
                r#"CONCAT(UPPER(LEFT("name", 1)), LOWER(SUBSTRING("name", 2))) = "name""#,
                &[1, 3, 6, 8],
            ),
            // 数值函数与算术
            (r#"ABS(-5) = 5"#, &[1, 2, 3, 4, 5, 6, 7, 8]),
            (r#""id" + 1 = 3"#, &[2]),
            (r#""id" * 2 >= 14"#, &[7, 8]),
            (r#""id" / 2 = 2"#, &[4, 5]),
            (r#""id" % 2 = 0"#, &[2, 4, 6, 8]),
            (r#""score" / 2 > 45"#, &[1, 5]),
            (r#"ROUND("score", 0) >= 90"#, &[1, 5]),
            (r#"FLOOR("score") = 88"#, &[3]),
            (r#"CEIL("score") = 72"#, &[2]),
            (r#"POWER(2, 3) = 8"#, &[1, 2, 3, 4, 5, 6, 7, 8]),
            (r#"SQRT(9) = 3"#, &[1, 2, 3, 4, 5, 6, 7, 8]),
            (r#"MOD(7, 3) = 1"#, &[1, 2, 3, 4, 5, 6, 7, 8]),
            // 布尔、日期、COALESCE/IFNULL、字符串拼接
            (r#""active" = TRUE"#, &[1, 3, 4, 6, 8]),
            (r#""active" = FALSE"#, &[2, 5, 7]),
            (r#""born" >= DATE '1990-01-01'"#, &[1, 2, 6, 8]),
            (r#""born" < TIMESTAMP '1990-01-01 00:00:00'"#, &[3, 4, 7]),
            (r#"COALESCE("name", 'unknown') = 'unknown'"#, &[5]),
            (r#"IFNULL("score", 0) = 0"#, &[6]),
            (r#"CONCAT("tag", "id") = 'A1'"#, &[1]),
            (r#""city" || '-' || "tag" = 'Beijing-A'"#, &[1]),
            (r#"1 = 1"#, &[1, 2, 3, 4, 5, 6, 7, 8]),
            (r#""id" = 1.0"#, &[1]),
            (r#" -"id" = -3"#, &[3]),
            (
                r#""id" <> 1 AND ("city" = 'Shanghai' OR "score" >= 85)"#,
                &[2, 3, 5, 6, 8],
            ),
        ];
        assert!(
            samples.len() >= 50,
            "需要至少 50 条表达式样例，实际 {}",
            samples.len()
        );
        for (index, (expression, expected)) in samples.iter().enumerate() {
            let actual = matching_ids(expression);
            assert_eq!(
                actual,
                expected.to_vec(),
                "样例 #{} 失败: {expression}",
                index + 1
            );
        }
    }

    #[test]
    fn where_clause_ast_and_three_valued_logic() {
        let clause = WhereClause::parse(r#""id" = 1 AND "name" LIKE 'A%'"#).unwrap();
        let expr = clause.expr();
        assert!(matches!(
            expr,
            hgis_data::where_clause::Expr::Binary {
                op: BinaryOp::And,
                ..
            }
        ));

        let schema = schema();
        let clause = parse_where_clause(r#""name" = 'Alice'"#).unwrap();
        let compiled = clause.compile(&schema).unwrap();
        let attrs = vec![
            Scalar::Int64(5),
            Scalar::Null,
            text("Beijing"),
            Scalar::Float64(91.0),
            Scalar::Null,
            Scalar::Bool(false),
            Scalar::Null,
            Scalar::Null,
            Scalar::Null,
        ];
        assert_eq!(compiled.evaluate_attributes(&attrs), SqlBool::Unknown);
        assert!(!compiled.matches_attributes(&attrs));

        let negated = parse_where_clause(r#"NOT "name" = 'Alice'"#).unwrap();
        let compiled = negated.compile(&schema).unwrap();
        assert_eq!(compiled.evaluate_attributes(&attrs), SqlBool::Unknown);
        assert!(!compiled.matches_attributes(&attrs));
    }

    #[test]
    fn where_clause_error_reports_line_and_column() {
        fn error(input: &str) -> WhereClauseError {
            parse_where_clause(input).unwrap_err()
        }

        // EOF / 缺少右操作数：第 1 行第 7 列
        let err = error(r#""id" ="#);
        assert_eq!((err.line(), err.column()), (1, 7), "{err}");
        assert!(err.to_string().contains("第 1 行第 7 列"), "{err}");

        // 多行输入：错误定位到实际出错行
        let err = error("\"id\" = 1\nAND \"name\" =");
        assert_eq!(err.line(), 2, "{err}");
        assert_eq!(err.column(), 13, "{err}");

        // 非法字符
        let err = error(r#""id" @ 1"#);
        assert_eq!((err.line(), err.column()), (1, 6), "{err}");

        // 未闭合字符串：指向字符串起始引号
        let err = error(r#""name" = 'abc"#);
        assert_eq!((err.line(), err.column()), (1, 10), "{err}");

        // 未闭合引号字段
        let err = error(r#""name = 'abc'"#);
        assert_eq!((err.line(), err.column()), (1, 1), "{err}");

        // 缺少右括号
        let err = error(r#"("id" = 1"#);
        assert_eq!((err.line(), err.column()), (1, 10), "{err}");

        // IN 空列表
        let err = error(r#""id" IN ()"#);
        assert_eq!((err.line(), err.column()), (1, 10), "{err}");

        // 未知函数：定位到函数名
        let err = error(r#""id" = FOO(1)"#);
        assert_eq!((err.line(), err.column()), (1, 8), "{err}");

        // 编译期未知字段：定位到字段
        let clause = parse_where_clause("\"id\" = 1\nAND \"missing\" = 2").unwrap();
        let err = clause.compile(&schema()).unwrap_err();
        assert_eq!((err.line(), err.column()), (2, 5), "{err}");

        // 编译期类型不兼容：定位到比较运算/字段
        let clause = parse_where_clause(r#""name" = 123"#).unwrap();
        let err = clause.compile(&schema()).unwrap_err();
        assert_eq!(err.line(), 1, "{err}");
        assert!(err.column() > 0, "{err}");
    }

    #[test]
    fn where_clause_filter_preserves_schema_crs_and_fids() {
        let collection = collection();
        let clause = parse_where_clause(r#""city" = 'Beijing'"#).unwrap();
        let filtered = filter_collection(&collection, &clause).unwrap();
        assert_eq!(filtered.schema(), collection.schema());
        assert_eq!(filtered.len(), 3);
        assert_eq!(filtered.fid(0), Some(0));
        assert_eq!(filtered.fid(1), Some(4));
        assert_eq!(filtered.fid(2), Some(7));

        let indices = clause.matching_indices(&collection).unwrap();
        assert_eq!(indices, vec![0, 4, 7]);
    }
}
