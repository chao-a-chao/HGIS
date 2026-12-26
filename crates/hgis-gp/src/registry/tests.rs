//! ToolDef DSL 与工具注册表测试（先写测试再实现）。

use std::sync::{Arc, Mutex};

use hgis_core::{CancellationToken, HgisError};
use serde_json::json;

use super::*;

fn tool_id(text: &str) -> ToolId {
    ToolId::new(text).expect("工具 ID")
}

fn category_id(text: &str) -> CategoryId {
    CategoryId::new(text).expect("分类 ID")
}

fn sample_registry() -> ToolRegistry {
    ToolRegistry::with_builtins().expect("内置注册表")
}

#[test]
fn tool_and_category_id_validation_and_serde() {
    let id = tool_id("analysis.buffer");
    assert_eq!(id.as_str(), "analysis.buffer");
    assert_eq!(id.to_string(), "analysis.buffer");
    assert_eq!("analysis.buffer".parse::<ToolId>().expect("解析"), id);
    assert_eq!(String::from(id.clone()), "analysis.buffer");
    assert!(ToolId::new("a".repeat(64)).is_ok());
    assert!(ToolId::new("a1._-b").is_ok());

    for text in [
        "",
        "Analysis.Buffer",
        "analysis buffer",
        " analysis",
        ".x",
        "-x",
        "工具",
    ] {
        let err = ToolId::new(text).expect_err("应拒绝非法工具 ID");
        assert!(err.to_string().contains("非法工具 ID"), "{err}");
    }
    assert!(ToolId::new("a".repeat(65)).is_err());

    let json = serde_json::to_string(&id).expect("序列化");
    assert_eq!(json, "\"analysis.buffer\"");
    assert_eq!(serde_json::from_str::<ToolId>(&json).expect("反序列化"), id);
    assert!(serde_json::from_str::<ToolId>("\"Bad Id\"").is_err());

    let cat = category_id("data.management");
    assert_eq!(cat.as_str(), "data.management");
    assert_eq!(cat.to_string(), "data.management");
    assert_eq!("data.management".parse::<CategoryId>().expect("解析"), cat);
    assert!(CategoryId::new("Data Management").is_err());
    assert!(CategoryId::new("").is_err());
}

#[test]
fn param_type_validation_rejects_bad_values_with_readable_errors() {
    assert!(ParamType::String.validate_value(&json!("abc")).is_ok());
    assert!(ParamType::String.validate_value(&json!(1)).is_err());
    assert!(ParamType::Integer.validate_value(&json!(3)).is_ok());
    assert!(ParamType::Integer.validate_value(&json!(3.5)).is_err());
    assert!(ParamType::Number.validate_value(&json!(3.5)).is_ok());
    assert!(ParamType::Number.validate_value(&json!("3.5")).is_err());
    assert!(ParamType::Boolean.validate_value(&json!(true)).is_ok());
    assert!(ParamType::Boolean.validate_value(&json!("true")).is_err());

    let enum_ty = ParamType::Enum {
        values: vec!["nearest".into(), "bilinear".into()],
    };
    assert!(enum_ty.validate_value(&json!("nearest")).is_ok());
    let err = enum_ty
        .validate_value(&json!("cubic"))
        .expect_err("枚举应拒绝");
    assert!(err.to_string().contains("cubic"), "{err}");
    assert!(enum_ty.validate_value(&json!(1)).is_err());

    let multi = ParamType::MultiValue {
        item: Box::new(ParamType::Integer),
    };
    assert!(multi.validate_value(&json!([1, 2, 3])).is_ok());
    let err = multi
        .validate_value(&json!([1, "x"]))
        .expect_err("多值应校验元素");
    assert!(err.to_string().contains("[1]"), "{err}");
    assert!(multi.validate_value(&json!(1)).is_err());

    assert!(ParamType::Layer.validate_value(&json!("roads")).is_ok());
    assert!(ParamType::Layer.validate_value(&json!("")).is_err());
    assert!(ParamType::Raster.validate_value(&json!(42)).is_err());
    assert!(ParamType::Table.validate_value(&json!("roads")).is_ok());
    assert!(ParamType::Field.validate_value(&json!("name")).is_ok());
    assert!(
        ParamType::Workspace
            .validate_value(&json!("/tmp/ws"))
            .is_ok()
    );
    assert!(ParamType::Folder.validate_value(&json!("/tmp")).is_ok());
    assert!(ParamType::File.validate_value(&json!("a.shp")).is_ok());
    assert!(
        ParamType::Expression
            .validate_value(&json!("[a] + 1"))
            .is_ok()
    );
    assert!(
        ParamType::CoordinateSystem
            .validate_value(&json!("EPSG:4326"))
            .is_ok()
    );
    assert!(
        ParamType::Extent
            .validate_value(&json!([0, 0, 10, 10]))
            .is_ok()
    );
    assert!(
        ParamType::Extent
            .validate_value(&json!([0, 0, 10]))
            .is_err()
    );
}

#[test]
fn param_def_builder_and_definition_validation() {
    let p = param("distance", "缓冲距离", ParamType::Number)
        .required()
        .with_description("单位为图层坐标系单位");
    assert_eq!(p.name, "distance");
    assert_eq!(p.title, "缓冲距离");
    assert!(p.required);
    assert!(p.default.is_none());
    assert_eq!(p.description, "单位为图层坐标系单位");

    let opt = param("dissolve", "融合", ParamType::Boolean)
        .optional()
        .with_default(json!(false));
    assert!(!opt.required);
    assert_eq!(opt.default, Some(json!(false)));

    let bad = param("x", "X", ParamType::Integer)
        .required()
        .with_default(json!(1));
    assert!(bad.validate_definition().is_err());

    let bad = param("x", "X", ParamType::Integer)
        .optional()
        .with_default(json!("1"));
    assert!(bad.validate_definition().is_err());

    assert!(
        param("bad name", "坏名字", ParamType::String)
            .validate_definition()
            .is_err()
    );
    assert!(
        param("1abc", "坏名字", ParamType::String)
            .validate_definition()
            .is_err()
    );
    assert!(
        param("ok_name1", "好名字", ParamType::String)
            .validate_definition()
            .is_ok()
    );

    let empty_enum = param("method", "方法", ParamType::Enum { values: vec![] });
    assert!(empty_enum.validate_definition().is_err());
    let dup_enum = param(
        "method",
        "方法",
        ParamType::Enum {
            values: vec!["a".into(), "a".into()],
        },
    );
    assert!(dup_enum.validate_definition().is_err());
}

#[test]
fn tool_def_dsl_builds_declarative_metadata() {
    let def = tool_def! {
        id: "analysis.buffer",
        category: "analysis",
        title: "缓冲区",
        description: "为输入要素生成指定距离的缓冲区。",
        params: [
            param("in_features", "输入要素", ParamType::Layer).required(),
            param("distance", "缓冲距离", ParamType::Number).required(),
            param("dissolve", "融合相邻缓冲区", ParamType::Boolean)
                .optional()
                .with_default(json!(false)),
        ],
        outputs: [
            output("out_features", "输出要素类", OutputKind::FeatureClass),
        ],
        environment: [
            env(EnvironmentKey::OutputCrs, "输出坐标系"),
            env(EnvironmentKey::ParallelFactor, "并行因子")
                .optional()
                .with_default(json!(1)),
        ],
        validators: [
            |input: &ToolInput| {
                let distance = input.get_f64("distance")?;
                if distance <= 0.0 {
                    return Err(HgisError::InvalidInput("distance 必须大于 0".into()));
                }
                Ok(())
            },
        ],
        executor: |input: &ToolInput, ctx: &ToolContext| {
            ctx.report_progress(1, Some(1), "完成");
            let mut out = ToolOutputs::new();
            out.insert(
                "out_features",
                json!(format!(
                    "buffer:{}:{}",
                    input.get_str("in_features")?,
                    input.get_f64("distance")?
                )),
            );
            Ok(out)
        },
    }
    .expect("工具定义");

    assert_eq!(def.id.as_str(), "analysis.buffer");
    assert_eq!(def.category.as_str(), "analysis");
    assert_eq!(def.title, "缓冲区");
    assert_eq!(def.params.len(), 3);
    assert_eq!(def.outputs.len(), 1);
    assert_eq!(def.environment.len(), 2);
    assert_eq!(def.validator_count(), 1);
    assert!(def.has_executor());

    let metadata = def.metadata();
    assert_eq!(metadata.id, def.id);
    assert_eq!(metadata.params[0].name, "in_features");
    assert_eq!(metadata.outputs[0].kind, OutputKind::FeatureClass);

    let json = serde_json::to_value(&metadata).expect("元数据序列化");
    assert_eq!(json["id"], "analysis.buffer");
    assert_eq!(json["category"], "analysis");
    assert_eq!(json["params"][1]["type"], "number");
    assert_eq!(json["outputs"][0]["kind"], "feature_class");
    assert_eq!(json["environment"][0]["key"], "output_crs");
    let back: ToolMetadata = serde_json::from_value(json).expect("元数据反序列化");
    assert_eq!(back, metadata);
}

#[test]
fn tool_id_helper_and_alias_macro() {
    assert_eq!(tool_id("sample.add").as_str(), "sample.add");
    assert!(ToolId::new("Bad Id").is_err());

    let def = tool_def! {
        id: "sample.echo",
        category: "sample",
        title: "回显",
        description: "",
        params: [param("text", "文本", ParamType::String).required()],
        outputs: [output("text", "文本", OutputKind::Value)],
        environment: [],
        validators: [],
        executor: |input: &ToolInput, _ctx: &ToolContext| {
            let mut out = ToolOutputs::new();
            out.insert("text", json!(input.get_str("text")?));
            Ok(out)
        },
    }
    .expect("定义");
    assert_eq!(def.id, tool_id("sample.echo"));
}

#[test]
fn registry_registers_categories_and_tools_and_rejects_invalid() {
    let mut registry = ToolRegistry::new();
    assert!(registry.is_empty());
    assert_eq!(registry.len(), 0);

    let cat = ToolCategory::new(category_id("sample"), "示例").with_description("示例工具箱");
    registry.register_category(cat.clone()).expect("注册分类");
    let dup = registry.register_category(cat);
    assert!(dup.is_err(), "重复分类应拒绝");
    assert!(
        registry
            .register_category(ToolCategory::new(category_id("bad"), "  "))
            .is_err()
    );

    let missing_cat = tool_def! {
        id: "x.tool",
        category: "nope",
        title: "X",
        description: "",
        params: [],
        outputs: [],
        environment: [],
        validators: [],
        executor: |_: &ToolInput, _: &ToolContext| Ok(ToolOutputs::new()),
    }
    .expect("定义");
    let err = registry
        .register(missing_cat)
        .expect_err("分类不存在应拒绝");
    assert!(err.to_string().contains("分类"), "{err}");

    let def = sample_echo_def();
    registry.register(def.clone()).expect("注册工具");
    assert_eq!(registry.len(), 1);
    assert!(!registry.is_empty());
    assert!(registry.contains(&tool_id("sample.echo")));
    assert!(registry.get(&tool_id("sample.echo")).is_some());
    assert!(registry.get(&tool_id("sample.missing")).is_none());
    assert_eq!(registry.tools().count(), 1);
    assert_eq!(registry.categories().count(), 1);
    assert_eq!(registry.tools_in_category(&category_id("sample")).len(), 1);
    assert!(
        registry
            .categories_for_tool(&tool_id("sample.echo"))
            .is_some()
    );

    let err = registry.register(def).expect_err("重复应拒绝");
    assert!(err.to_string().contains("已注册"), "{err}");

    let bad_title = tool_def! {
        id: "sample.bad",
        category: "sample",
        title: "  ",
        description: "",
        params: [],
        outputs: [],
        environment: [],
        validators: [],
        executor: |_: &ToolInput, _: &ToolContext| Ok(ToolOutputs::new()),
    }
    .expect("定义构造");
    assert!(registry.register(bad_title).is_err());
    assert_eq!(registry.len(), 1);

    let dup_param = tool_def! {
        id: "sample.dup_param",
        category: "sample",
        title: "重复参数",
        description: "",
        params: [
            param("a", "A", ParamType::Number).required(),
            param("a", "A2", ParamType::Number).optional(),
        ],
        outputs: [],
        environment: [],
        validators: [],
        executor: |_: &ToolInput, _: &ToolContext| Ok(ToolOutputs::new()),
    }
    .expect("定义构造");
    assert!(registry.register(dup_param).is_err());

    let dup_output = tool_def! {
        id: "sample.dup_out",
        category: "sample",
        title: "重复输出",
        description: "",
        params: [],
        outputs: [
            output("x", "X", OutputKind::Value),
            output("x", "X2", OutputKind::Value),
        ],
        environment: [],
        validators: [],
        executor: |_: &ToolInput, _: &ToolContext| Ok(ToolOutputs::new()),
    }
    .expect("定义构造");
    assert!(registry.register(dup_output).is_err());

    let dup_env = tool_def! {
        id: "sample.dup_env",
        category: "sample",
        title: "重复环境",
        description: "",
        params: [],
        outputs: [],
        environment: [
            env(EnvironmentKey::OutputCrs, "坐标系"),
            env(EnvironmentKey::OutputCrs, "坐标系2"),
        ],
        validators: [],
        executor: |_: &ToolInput, _: &ToolContext| Ok(ToolOutputs::new()),
    }
    .expect("定义构造");
    assert!(registry.register(dup_env).is_err());

    let bad_env = tool_def! {
        id: "sample.bad_env",
        category: "sample",
        title: "坏环境",
        description: "",
        params: [],
        outputs: [],
        environment: [env(EnvironmentKey::CellSize, "像元大小").with_default(json!(1))],
        validators: [],
        executor: |_: &ToolInput, _: &ToolContext| Ok(ToolOutputs::new()),
    }
    .expect("定义构造");
    assert!(registry.register(bad_env).is_err());
    assert_eq!(registry.len(), 1, "失败注册不应改变注册表");
}

#[test]
fn registry_call_validates_inputs_defaults_unknown_fields_and_validators() {
    let registry = sample_registry();
    let add = tool_id("sample.add");

    let out = registry
        .call_json(&add, r#"{"a": 2, "b": 3}"#)
        .expect("调用成功");
    assert_eq!(out["sum"], json!(5.0));

    let out = registry
        .call_json(&add, r#"{"a": 2, "b": 3, "scale": 2.5}"#)
        .expect("调用成功");
    assert_eq!(out["sum"], json!(12.5));

    let err = registry.call_json(&add, r#"{"a": 2}"#).expect_err("缺必填");
    assert!(err.to_string().contains("params.b"), "{err}");

    let err = registry
        .call_json(&add, r#"{"a": 2, "b": 3, "nope": 1}"#)
        .expect_err("未知字段");
    assert!(err.to_string().contains("params.nope"), "{err}");

    let err = registry
        .call_json(&add, r#"{"a": "2", "b": 3}"#)
        .expect_err("类型错误");
    assert!(err.to_string().contains("params.a"), "{err}");

    let err = registry
        .call_json(&add, r#"{"a": 2, "b": 3, "scale": 0}"#)
        .expect_err("验证器应拒绝");
    assert!(err.to_string().contains("scale"), "{err}");
    assert!(err.to_string().contains("校验"), "{err}");

    let err = registry
        .call_json(&tool_id("sample.nope"), r#"{}"#)
        .expect_err("未知工具");
    assert!(err.to_string().contains("未知工具"), "{err}");

    let err = ToolInput::from_json_str("[1,2,3]").expect_err("非对象应拒绝");
    assert!(err.to_string().contains("对象"), "{err}");
}

#[test]
fn registry_call_checks_outputs_env_progress_and_cancel() {
    let registry = sample_registry();
    let add = tool_id("sample.add");

    let mut reg = ToolRegistry::new();
    reg.register_category(ToolCategory::new(category_id("sample"), "示例"))
        .expect("分类");
    reg.register(
        tool_def! {
            id: "sample.no_output",
            category: "sample",
            title: "无输出",
            description: "",
            params: [],
            outputs: [output("value", "值", OutputKind::Value)],
            environment: [],
            validators: [],
            executor: |_: &ToolInput, _: &ToolContext| Ok(ToolOutputs::new()),
        }
        .expect("定义"),
    )
    .expect("注册");
    let err = reg
        .call(&tool_id("sample.no_output"), ToolInput::new())
        .expect_err("缺输出应报错");
    assert!(err.to_string().contains("outputs.value"), "{err}");

    let seen = Arc::new(Mutex::new(Vec::new()));
    let seen_clone = Arc::clone(&seen);
    let mut reg2 = ToolRegistry::new();
    reg2.register_category(ToolCategory::new(category_id("sample"), "示例"))
        .expect("分类");
    reg2.register(
        tool_def! {
            id: "sample.env",
            category: "sample",
            title: "环境",
            description: "",
            params: [],
            outputs: [output("out", "输出", OutputKind::Value)],
            environment: [
                env(EnvironmentKey::ParallelFactor, "并行因子")
                    .optional()
                    .with_default(json!(2)),
                env(EnvironmentKey::OutputCrs, "输出坐标系").required(),
            ],
            validators: [],
            executor: move |_: &ToolInput, ctx: &ToolContext| {
                let seen = ctx.environment(EnvironmentKey::ParallelFactor).cloned();
                let crs = ctx.environment(EnvironmentKey::OutputCrs).cloned();
                seen_clone.lock().expect("锁").push((seen, crs));
                let mut out = ToolOutputs::new();
                out.insert("out", json!("ok"));
                Ok(out)
            },
        }
        .expect("定义"),
    )
    .expect("注册");

    let err = reg2
        .call(&tool_id("sample.env"), ToolInput::new())
        .expect_err("缺环境应报错");
    assert!(err.to_string().contains("output_crs"), "{err}");

    let options = ToolCallOptions::new()
        .with_environment(EnvironmentKey::OutputCrs, json!("EPSG:4326"))
        .with_environment(EnvironmentKey::ParallelFactor, json!(8));
    let out = reg2
        .call_with(&tool_id("sample.env"), ToolInput::new(), &options)
        .expect("调用成功");
    assert_eq!(out["out"], json!("ok"));
    {
        let seen = seen.lock().expect("锁");
        assert_eq!(seen[0].0, Some(json!(8)));
        assert_eq!(seen[0].1, Some(json!("EPSG:4326")));
    }

    let progress = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&progress);
    let mut reg3 = ToolRegistry::new();
    reg3.register_category(ToolCategory::new(category_id("sample"), "示例"))
        .expect("分类");
    reg3.register(
        tool_def! {
            id: "sample.progress",
            category: "sample",
            title: "进度",
            description: "",
            params: [],
            outputs: [],
            environment: [],
            validators: [],
            executor: |_: &ToolInput, ctx: &ToolContext| {
                ctx.report_progress(1, Some(4), "第一步");
                ctx.report_progress(4, Some(4), "完成");
                Ok(ToolOutputs::new())
            },
        }
        .expect("定义"),
    )
    .expect("注册");
    let options = ToolCallOptions::new().with_progress(move |p| {
        sink.lock().expect("锁").push(p);
    });
    reg3.call_with(&tool_id("sample.progress"), ToolInput::new(), &options)
        .expect("调用成功");
    let progress = progress.lock().expect("锁");
    assert_eq!(progress.len(), 2);
    assert_eq!(progress[0].current, 1);
    assert_eq!(progress[0].total, Some(4));
    assert_eq!(progress[0].message, "第一步");
    assert_eq!(progress[1].percent(), Some(100));

    let token = CancellationToken::new();
    token.cancel();
    let options = ToolCallOptions::new().with_cancel(token);
    let err = registry
        .call_with(&add, ToolInput::new(), &options)
        .expect_err("预取消应拒绝");
    assert!(matches!(err, HgisError::Cancelled), "{err}");
}

#[test]
fn executor_and_validator_can_be_registered_after_tool() {
    let mut registry = ToolRegistry::new();
    registry
        .register_category(ToolCategory::new(category_id("sample"), "示例"))
        .expect("分类");

    let def = tool_def! {
        id: "sample.late",
        category: "sample",
        title: "延迟执行器",
        description: "",
        params: [param("x", "输入", ParamType::Integer).required()],
        outputs: [output("y", "输出", OutputKind::Value)],
        environment: [],
        validators: [],
        executor: |_: &ToolInput, _: &ToolContext| Ok(ToolOutputs::new()),
    }
    .expect("定义")
    .without_executor();
    registry.register(def).expect("注册");
    assert_eq!(
        registry
            .get(&tool_id("sample.late"))
            .expect("存在")
            .executor_count(),
        0
    );
    let err = registry
        .call_json(&tool_id("sample.late"), r#"{"x": 1}"#)
        .expect_err("无执行器应报错");
    assert!(err.to_string().contains("未注册执行器"), "{err}");

    registry
        .register_validator(&tool_id("sample.late"), |input: &ToolInput| {
            if input.get_i64("x")? < 0 {
                return Err(HgisError::InvalidInput("x 不能为负".into()));
            }
            Ok(())
        })
        .expect("注册验证器");
    assert_eq!(
        registry
            .get(&tool_id("sample.late"))
            .expect("存在")
            .validator_count(),
        1
    );
    registry
        .register_executor(
            &tool_id("sample.late"),
            |input: &ToolInput, _ctx: &ToolContext| {
                let mut out = ToolOutputs::new();
                out.insert("y", json!(input.get_i64("x")? * 2));
                Ok(out)
            },
        )
        .expect("注册执行器");
    assert!(
        registry
            .get(&tool_id("sample.late"))
            .expect("存在")
            .has_executor()
    );

    let err = registry
        .call_json(&tool_id("sample.late"), r#"{"x": -1}"#)
        .expect_err("验证器应拒绝");
    assert!(err.to_string().contains("不能为负"), "{err}");
    let out = registry
        .call_json(&tool_id("sample.late"), r#"{"x": 21}"#)
        .expect("调用成功");
    assert_eq!(out["y"], json!(42));

    assert!(
        registry
            .register_executor(&tool_id("sample.nope"), |_: &ToolInput, _: &ToolContext| {
                Ok(ToolOutputs::new())
            })
            .is_err()
    );
    assert!(
        registry
            .register_validator(&tool_id("sample.nope"), |_: &ToolInput| Ok(()))
            .is_err()
    );
}

#[test]
fn builtin_sample_tool_is_discoverable_by_catalog_and_callable() {
    let registry = sample_registry();
    assert!(!registry.is_empty());
    let catalog = registry.catalog();
    assert!(catalog.categories.iter().any(|c| c.id.as_str() == "sample"));
    assert!(catalog.tools.iter().any(|t| t.id.as_str() == "sample.add"));
    let meta = registry
        .metadata(&tool_id("sample.add"))
        .expect("发现示例工具");
    assert_eq!(meta.category.as_str(), "sample");
    assert_eq!(meta.title, "两数相加");
    assert_eq!(meta.params.len(), 3);
    assert_eq!(meta.outputs.len(), 1);
    assert!(
        meta.environment
            .iter()
            .any(|e| e.key == EnvironmentKey::ParallelFactor)
    );

    let json = registry.catalog_json().expect("目录 JSON");
    let value: serde_json::Value = serde_json::from_str(&json).expect("解析");
    assert!(
        value["tools"]
            .as_array()
            .expect("tools")
            .iter()
            .any(|t| t["id"] == "sample.add")
    );

    let out = registry
        .call_json(&tool_id("sample.add"), r#"{"a": 10, "b": 5}"#)
        .expect("调用示例工具");
    assert_eq!(out["sum"], json!(15.0));

    let out = registry
        .call_json(
            &tool_id("sample.greet"),
            r#"{"name": "HGIS", "loud": true}"#,
        )
        .expect("调用示例工具");
    assert_eq!(out["message"], json!("HELLO, HGIS!"));
}

#[test]
fn sample_tool_defs_are_valid_and_registry_default_is_empty() {
    let defs = sample_tools().expect("内置示例定义");
    assert!(defs.len() >= 2);
    for def in &defs {
        def.validate_definition().expect("示例定义合法");
        assert!(def.has_executor());
    }
    let empty = ToolRegistry::default();
    assert!(empty.is_empty());
    assert!(empty.catalog().tools.is_empty());
}

fn sample_echo_def() -> ToolDef {
    tool_def! {
        id: "sample.echo",
        category: "sample",
        title: "回显",
        description: "原样返回文本。",
        params: [param("text", "文本", ParamType::String).required()],
        outputs: [output("text", "文本", OutputKind::Value)],
        environment: [],
        validators: [],
        executor: |input: &ToolInput, _ctx: &ToolContext| {
            let mut out = ToolOutputs::new();
            out.insert("text", json!(input.get_str("text")?));
            Ok(out)
        },
    }
    .expect("定义")
}
