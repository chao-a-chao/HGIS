# 35 · ToolDef 与工具注册表口径（T2020）

> 任务：T2020「ToolDef DSL 与工具注册表」（P2 / E22，L，依赖 T0041）。
> 交付：声明式工具定义、分类、参数、输出、环境、验证器、执行器注册。
> 验收：示例工具可被 UI/CLI 发现并调用。
> 验证：`cargo test -p hgis-gp registry`。
> 范围：本任务只落地工具声明与注册/调用骨架；参数系统细化为 T2021，环境继承为 T2022，执行引擎（后台任务、取消预算、panic 隔离）为 T2023，工具箱 UI 为 T2025。

## 1. 模块与公开 API（`hgis_gp::registry`）

| 文件 | 职责 |
| --- | --- |
| `crates/hgis-gp/src/registry/mod.rs` | 声明式 ToolDef、分类/参数/输出/环境类型、验证器/执行器注册、注册表与内置示例工具 |
| `crates/hgis-gp/src/registry/tests.rs` | 11 项测试：ID/元数据序列化、类型校验、DSL、注册拒绝规则、调用管线、环境/进度/取消、延迟注册执行器、示例工具发现调用 |

| 类型 / 函数 | 说明 |
| --- | --- |
| `ToolId` / `CategoryId` | 稳定 ID（`[a-z0-9._-]`，1–64 字符，以字母/数字开头）；`new/as_str/FromStr/Display`，serde 往返校验 |
| `ToolCategory` | 分类：`id/title/description/parent`；`new/with_description/with_parent/validate_definition` |
| `ParamType` | 参数类型声明：`String/Integer/Number/Boolean/Enum{values}/Layer/Table/Field/Workspace/Folder/File/Raster/Expression/CoordinateSystem/Extent/MultiValue{item}`；`type_name/validate_definition/validate_value` |
| `ParamDef`（`param(...)`） | 参数：`name/title/param_type/required/default/description`；链式 `required/optional/with_default/with_description` |
| `OutputKind` / `OutputDef`（`output(...)`） | 输出类型与声明：`name/title/kind/required/description` |
| `EnvironmentKey` / `EnvDef`（`env(...)`） | 环境键（输出坐标系/范围/像元/容差/并行因子/临时空间/压缩/捕捉栅格/掩膜）与声明：`key/title/required/default/description` |
| `ToolInput` / `ToolOutputs` | JSON 对象参数/输出；`ToolInput::from_json_str`、`get/get_str/get_f64/get_i64/get_bool`；`ToolOutputs::insert/get/to_json_string/to_json_pretty`、按输出名索引 |
| `ToolValidator` / `ToolExecutor` | 验证器 `Fn(&ToolInput) -> Result<()>`；执行器 `Fn(&ToolInput, &ToolContext) -> Result<ToolOutputs>`（均 `Send + Sync`） |
| `ToolProgress` / `ToolContext` | 进度（`current/total/message/percent`）与上下文（取消令牌、环境值、进度回调） |
| `ToolCallOptions` | 单次调用选项：`with_cancel/with_environment/with_progress` |
| `ToolDef` | 声明式定义：元数据 + 多个验证器 + 可选执行器；`with_param/with_output/with_environment/with_validator/with_executor/without_executor`、`validate_definition/metadata/call` |
| `ToolMetadata` / `ToolCatalog` | 可序列化元数据与目录（分类 + 工具），供 UI/CLI/Python/MCP/ModelBuilder 共用 |
| `ToolRegistry` | `new/with_builtins`、`register_category/register`、`register_executor/register_validator`、`get/contains/len/is_empty`、`categories/category/tools/tools_in_category/metadata/metadata_list/catalog/catalog_json`、`call/call_with/call_json` |
| `tool_def!` | 声明宏（返回 `Result<ToolDef>`），字段固定顺序：`id/category/title/description/params/outputs/environment/validators/executor` |
| `sample_tools` | 内置示例定义：`sample.add`（两数相加）、`sample.greet`（问候） |

## 2. 声明式 ToolDef DSL

```rust
use hgis_core::HgisError;
use hgis_gp::{
    EnvironmentKey, OutputKind, ParamType, ToolContext, ToolDef, ToolInput, ToolOutputs, env,
    output, param, tool_def,
};
use serde_json::json;

let def: ToolDef = tool_def! {
    id: "analysis.buffer",
    category: "analysis",
    title: "缓冲区",
    description: "为输入要素生成指定距离的缓冲区。",
    params: [
        param("in_features", "输入要素", ParamType::Layer).required(),
        param("distance", "缓冲距离", ParamType::Number).required(),
        param("dissolve", "融合", ParamType::Boolean).optional().with_default(json!(false)),
    ],
    outputs: [output("out_features", "输出要素类", OutputKind::FeatureClass)],
    environment: [
        env(EnvironmentKey::OutputCrs, "输出坐标系"),
        env(EnvironmentKey::ParallelFactor, "并行因子").optional().with_default(json!(1)),
    ],
    validators: [
        |input: &ToolInput| {
            if input.get_f64("distance")? <= 0.0 {
                return Err(HgisError::InvalidInput("distance 必须大于 0".into()));
            }
            Ok(())
        },
    ],
    executor: |input: &ToolInput, ctx: &ToolContext| {
        ctx.report_progress(1, Some(1), "完成");
        let mut out = ToolOutputs::new();
        out.insert("out_features", json!(input.get_str("in_features")?));
        Ok(out)
    },
}?;
```

- 声明宏对 ID/分类做一次性解析，非法 ID 以 `Err` 返回而不是 panic；也可用 `ToolDef::new(ToolId, CategoryId, title)` + 链式构建器。
- 元数据（`ToolMetadata`）可 JSON 往返，参数类型以 `{"type": "number"}` 平铺进参数对象，输出类型/环境键使用 snake_case。

## 3. 定义校验与注册规则

- 分类：标题非空；不能以自身为父分类；重复 ID 拒绝；父分类须先注册。
- 工具：标题非空；参数名/输出名为字母、数字、下划线且不以数字开头；参数/输出/环境键不得重复；分类须已注册；重复工具 ID 拒绝。
- 参数：必填与默认值互斥；默认值必须通过类型校验；枚举非空、取值非空且不重复；多值元素类型递归校验。
- 输出：默认必填，可用 `optional()` 标记可选。
- 环境：默认必填，可用 `optional()` 标记可选；必填与默认值互斥。
- 注册失败不改变注册表；允许先注册无执行器的元数据（用于 UI 目录），调用时报 `未注册执行器`，之后可用 `register_executor` 挂载/替换、`register_validator` 追加验证器。

## 4. 调用管线（`ToolRegistry::call/call_with/call_json`）

顺序固定：

1. **未知工具**：`InvalidInput("未知工具：<id>")`；
2. **预取消检查**：令牌已取消 → `HgisError::Cancelled`（先于参数校验，避免无意义工作）；
3. **参数校验与默认值**：未知参数 `params.<name>` 拒绝；必填缺失可读报错；类型按 `ParamType` 校验（数组元素带 `[i]` 路径）；可选参数有默认值时填入，执行器拿到的参数已补全；
4. **验证器**：按注册顺序执行，错误包装为 `工具 <id> 校验失败：...`；
5. **取消检查**；
6. **环境合并**：声明默认值 → 调用方覆盖；必填环境缺失报 `缺少必填环境设置 <key>`；结果写入 `ToolContext::environment(key)`；
7. **执行器**：未注册执行器报错；执行期间可调用 `ctx.check_cancelled()` 与 `ctx.report_progress(...)`；
8. **输出校验**：未知输出 `outputs.<key>` 拒绝；必填输出缺失报 `缺少必填输出 outputs.<name>`。

## 5. 示例工具与 CLI 验收

内置注册表 `ToolRegistry::with_builtins()` 注册 `sample` 分类与两个示例工具：

| 工具 | 参数（默认值） | 输出 | 行为 / 验证 |
| --- | --- | --- | --- |
| `sample.add` | `a` 数值必填、`b` 数值必填、`scale` 数值可选（`1.0`） | `sum` | 验证器要求 `scale > 0`；返回 `(a + b) * scale`；声明 `parallel_factor` 环境默认 1 |
| `sample.greet` | `name` 字符串必填、`loud` 布尔可选（`false`） | `message` | `loud=true` 输出大写 `HELLO, <NAME>!`，否则 `Hello, <name>.` |

CLI 提供最小验收入口（`hgis-cli`，不引入新依赖）：

```sh
hgis-cli tools
hgis-cli tools --json
hgis-cli tool sample.add '{"a": 2, "b": 3, "scale": 2}'
hgis-cli tool sample.greet '{"name": "HGIS", "loud": true}'
```

退出码：`0` 成功；`1` 运行期错误（未知工具、参数/验证/输出错误）；`2` 用法错误（参数个数、非法工具 ID、未知选项）。

## 6. 测试覆盖与后续边界

`cargo test -p hgis-gp registry` 覆盖：

- `tool_and_category_id_validation_and_serde`：ID 规则与 serde 往返；
- `param_type_validation_rejects_bad_values_with_readable_errors`：各参数类型、枚举/多值/范围错误路径；
- `param_def_builder_and_definition_validation`：参数构造、默认值/必填互斥、非法名/枚举；
- `tool_def_dsl_builds_declarative_metadata`：`tool_def!` DSL、元数据字段与 JSON 往返；
- `tool_id_helper_and_alias_macro`：辅助构造与 DSL 别名；
- `registry_registers_categories_and_tools_and_rejects_invalid`：分类/工具注册、重复与非法定义拒绝、失败不改注册表；
- `registry_call_validates_inputs_defaults_unknown_fields_and_validators`：调用管线、默认值、未知字段、类型/验证器错误；
- `registry_call_checks_outputs_env_progress_and_cancel`：输出校验、环境默认/覆盖/必填、进度回调、预取消；
- `executor_and_validator_can_be_registered_after_tool`：元数据先注册、延迟挂载执行器/验证器；
- `builtin_sample_tool_is_discoverable_by_catalog_and_callable`：示例工具目录发现与调用；
- `sample_tool_defs_are_valid_and_registry_default_is_empty`：示例定义合法、默认注册表为空。

后续任务边界：

- T2021 参数系统：在 `ParamDef`/`ParamType` 基础上扩展完整 `ParamValue` 20 种类型、表单描述、联动与序列化；
- T2022 环境系统：在 `EnvDef`/`EnvironmentKey` 基础上实现输出 CRS/范围/像元/容差/并行因子/临时空间/压缩继承与覆盖；
- T2023 执行引擎：在 `ToolContext` 基础上实现后台任务、进度通道、内存预算、临时清理与 panic 隔离；
- T2025 工具箱 UI / T2080 CLI：直接消费 `ToolCatalog` 与 `ToolRegistry::call_with`。
