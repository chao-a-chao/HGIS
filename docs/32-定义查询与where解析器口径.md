# 32 · 定义查询与 where 解析器口径（T1005）

> 任务：T1005「定义查询与 where 解析器」（P1/E10，L，依赖 T0041）。
> 交付：ArcMap 风格表达式解析（引号字段、LIKE/IN/BETWEEN/IS NULL/函数）、过滤执行、错误定位。
> 验收：50 条表达式样例通过；语法错误给出行列号。
> 验证：`cargo test -p hgis-data where_clause`。

## 1. 模块与公开 API

| 位置 | 职责 |
| --- | --- |
| `crates/hgis-data/src/where_clause/mod.rs` | 公开类型、AST、编译校验（字段解析/类型检查）、三值求值、函数实现与要素集合过滤 |
| `crates/hgis-data/src/where_clause/lexer.rs` | 词法分析，token 携带字节偏移与 1 基行列号 |
| `crates/hgis-data/src/where_clause/parser.rs` | 递归下降语法分析（优先级与错误定位） |
| `crates/hgis-data/tests/where_clause.rs` | 50+ 条表达式样例、过滤执行、三值逻辑与错误行列号验收测试 |

公开入口（根模块与 `hgis_data::where_clause` 均可访问关键类型）：

- `parse_where_clause(input) -> Result<WhereClause, WhereClauseError>` / `WhereClause::parse`：解析为 AST，不依赖 Schema；
- `WhereClause::compile(&schema) -> Result<CompiledWhere, WhereClauseError>`：解析字段引用为列下标并做静态类型校验；
- `CompiledWhere::matches_row(&RowView)` / `matches_attributes(&[Scalar])` / `evaluate_attributes(&[Scalar]) -> SqlBool`：对单行/属性求值；
- `CompiledWhere::matching_indices(&FeatureCollection)` / `filter_collection`：返回匹配行下标或过滤后的新 `FeatureCollection`（顺序、Schema、CRS 与要素 ID 保持不变，选择位图重置）；
- `filter_collection(&collection, &clause) -> Result<FeatureCollection>`：解析结果直接过滤集合，编译错误转为 `DataError::InvalidFilter`（消息含行列号）；
- `WhereClause::matching_indices(&collection)` 返回源顺序行下标，可用于选择集；
- `WhereClauseError` 提供 `line()` / `column()` / `offset()` / `message()` / `span()`，`Display` 格式为 `第 L 行第 C 列: 消息`。

## 2. 词法与字段引用

- 字段：双引号 `"FIELD"`（内部 `""` 转义）、方括号 `[FIELD]`（内部 `]` 用 `]]` 转义），以及不以关键字开头的裸标识符（如 `id`）。
- 字段解析先按 Schema 精确匹配；未命中时按大小写不敏感匹配，若存在多个仅大小写不同的字段则报“字段名大小写歧义”；几何字段不能用于属性过滤。
- 字符串：单引号 `'text'`，内部单引号用 `''` 转义；支持多行字符串；不处理反斜杠转义。
- 数值：整数（i64，超出范围报错）、小数与科学计数法（f64，非有限值报错）；负号由一元 `-` 处理。
- 布尔：`TRUE` / `FALSE`（大小写不敏感）；空值：`NULL`。
- 日期：`DATE 'YYYY-MM-DD'`、`TIMESTAMP 'YYYY-MM-DD HH:MM:SS'` 与 `#...#` 均按文本字面量处理（Schema 暂无日期类型，ISO 文本按字典序比较）；不做日期合法性校验。
- 空白、`--` 行注释与 `/* ... */` 块注释（未闭合报错）会被跳过。

## 3. 语法、优先级与语义

优先级由低到高：

1. `OR`
2. `AND`
3. `NOT`（一元）
4. 比较与谓词尾部：`= <> != < <= > >=`、`[NOT] LIKE ... [ESCAPE 'c']`、`[NOT] IN (...)`、`[NOT] BETWEEN ... AND ...`、`IS [NOT] NULL`
5. `+ - ||`（`||` 为字符串拼接，`+` 两侧均为文本时拼接，否则数值相加）
6. `* / %`
7. 一元 `+ -`
8. 主表达式：字段、字面量、`(expr)`、函数调用

约定：

- 比较运算不再链式解析（`a = b = c` 报错并提示使用 AND/OR）；逻辑运算按短路式三值逻辑求值。
- `LIKE`：`%` 匹配任意长度（含空），`_` 匹配单个 Unicode 字符，区分大小写；`ESCAPE` 后必须为单字符字符串，用于把下一个通配符视作字面量。
- `IN` 列表必须非空；`BETWEEN` 上下界均包含，边界按 `target >= low AND target <= high` 求值。
- 除法：两侧均为整数时整除（截断），否则浮点除；除数为 0、数值溢出或非法运算返回 NULL（不匹配）。
- 函数名大小写不敏感；未知函数、参数个数错误在解析阶段报错并定位到函数名。

### 3.1 三值空值语义

- 与 NULL 的任何比较（包括 `= NULL`、`<> NULL`）、`LIKE`、`IN/BETWEEN` 均得到 Unknown；
- `NOT Unknown = Unknown`，`Unknown AND FALSE = FALSE`，`Unknown OR TRUE = TRUE`（其余 Kleene 规则）；
- `IS NULL` / `IS NOT NULL` 始终返回 True/False；
- `WHERE` 只保留结果为 True 的行，False 与 Unknown 均不匹配；需要排除空值时使用 `IS NULL` / `IS NOT NULL`。

### 3.2 函数表

| 函数 | 参数 | 返回与空值规则 |
| --- | --- | --- |
| `UPPER(s)` / `LOWER(s)` | 1 文本 | Unicode 大小写转换；NULL 传播 |
| `TRIM(s)` / `LTRIM(s)` / `RTRIM(s)` | 1 文本 | 去除两端/左/右空白；NULL 传播 |
| `LENGTH(s)` / `LEN(s)` / `CHAR_LENGTH(s)` | 1 文本 | Unicode 字符数（Int64） |
| `LEFT(s, n)` / `RIGHT(s, n)` | 文本、数值 | n<=0 返回空串；超出长度返回整串 |
| `SUBSTRING(s, start[, len])` / `SUBSTR` / `MID` | 文本、数值、可选数值 | start 为 1 基；start<=1 从头开始；len<=0 返回空串；越界截断 |
| `REPLACE(s, from, to)` | 3 文本 | 全部替换；任一参数 NULL 返回 NULL |
| `CONCAT(a, ...)` | 1+ 任意标量 | 按顺序转文本拼接，NULL 视为空串 |
| `ABS(x)` | 数值 | 绝对值；i64::MIN 溢出返回 NULL |
| `ROUND(x[, digits])` | 数值、可选数值 | 返回 Float64，digits 默认 0（四舍五入远离零），超出 [-15,15] 不缩放 |
| `FLOOR(x)` / `CEIL(x)` / `CEILING(x)` | 数值 | 返回 Float64 |
| `SQRT(x)` | 数值 | 负数返回 NULL |
| `POWER(x, y)` | 2 数值 | 非有限结果返回 NULL |
| `MOD(x, y)` | 2 数值 | 整数取余，否则浮点取模；除数为 0 返回 NULL |
| `COALESCE(a, ...)` / `IFNULL(a, b)` | 1+ / 2 | 返回第一个非 NULL 参数，全 NULL 返回 NULL |

除 `COALESCE` / `IFNULL` / `CONCAT` 外，严格函数任一参数为 NULL 时返回 NULL。

## 4. 类型检查与错误定位

- 编译期校验字段存在、函数参数、逻辑/算术/比较/谓词两侧类型兼容，以及顶层表达式结果为布尔（或 NULL）。例如 `"name" = 123`、`"age" LIKE '3%'`、`UPPER("age")` 都会给出编译错误。
- 所有错误为 `WhereClauseError`，`line` 与 `column` 均为 1 基；列按 Unicode 标量计数，制表符计 1 列；
- 语法错误定位到出错 token 的起始位置；EOF 缺少内容定位到输入末尾；未闭合字符串/引号字段定位到起始引号；未知函数定位到函数名；未知字段/类型不兼容定位到字段或子表达式起点；
- `Display` 输出 `第 {line} 行第 {column} 列: {message}`，转为 `DataError` 时保留完整定位信息。

## 5. 测试与验证

`tests/where_clause.rs` 覆盖：

- 72 条表达式样例（≥50）：字段引用、比较、逻辑与括号、LIKE/ESCAPE、IN、BETWEEN、IS NULL、三值空值、字符串函数、数值函数、日期字面量、布尔、COALESCE/IFNULL 与拼接；
- 每条样例同时验证 `CompiledWhere::matches_row` 与 `filter_collection` 结果一致；
- 过滤后保留 Schema 与要素 ID；`matching_indices` 返回源行下标；
- 多行输入、非法字符、未闭合字符串/引号、缺少括号、空 IN 列表、未知函数、编译期未知字段与类型不兼容的行列号定位。

验证命令：

```bash
export CARGO_TARGET_DIR=/Volumes/rj/code/HGIS/target
cargo test -p hgis-data where_clause
cargo fmt -p hgis-data -- --check
cargo clippy -p hgis-data --all-targets -- -D warnings
```

## 6. 当前边界

- 纯内存逐行求值，未下推到 SQLite/GDAL，也未构建表达式 JIT；大数据量定义查询的下推留待上层接入时优化；
- 不支持空间谓词/几何函数、子查询、CASE、CAST、窗口函数或聚合；
- 日期仅按文本比较，不解析时区/日历合法性；
- 函数为空值严格传播（除显式列出的例外）；`LIKE` 区分大小写，需要忽略大小写时与 `UPPER/LOWER` 组合使用。
