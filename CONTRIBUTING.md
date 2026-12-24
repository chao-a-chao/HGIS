# 贡献指南（Contributing to HGIS）

感谢您关注 HGIS！本项目欢迎社区提交 Issue、文档、测试、修复与新功能 PR。请先阅读以下规则，特别是**许可证、CLA 与审核机制**——HGIS 的所有合并决定均由项目作者本人审核批准。

- 项目许可：[PolyForm Noncommercial License 1.0.0](LICENSE)（仅限非商业用途；商业用途需取得[商业授权](COMMERCIAL-LICENSE.md)）
- 治理与权限：[GOVERNANCE.md](GOVERNANCE.md)
- 贡献者许可协议：[CLA.md](CLA.md)

## 1. 可以贡献什么

- Bug 报告：复现步骤、数据样例、日志、系统与版本信息；
- 文档：修正错别字、补充口径说明、翻译、示例；
- 测试：回归用例、边界与脏数据用例、性能基准；
- 代码：缺陷修复、新功能、性能优化、重构；
- 设计与审阅意见：架构、渲染、数据格式、交互体验等。

**先讨论再动手**：涉及新模块、公共 API 变更、破坏性变更、性能关键路径、引入新依赖或跨多个 crate 的改动，请先开 Issue（或 Draft PR）说明动机与方案，由作者确认方向后再实现，避免无效工作。

## 2. 提交 PR 前的准备

1. **Fork 仓库并创建分支**：`feat/xxx`、`fix/xxx`、`docs/xxx`（不要从他人分支直接提交）；
2. **同意 CLA**：首次 PR 需在描述中写明 `I have read and agree to the HGIS CLA v1.0`；机构贡献请按 [CLA.md](CLA.md) 附录 B 签署 CCLA；
3. **DCO 签署**：每个提交附带 `Signed-off-by: 姓名 <邮箱>`（`git commit -s`）；
4. **许可证兼容**：新增代码须为原创或来自许可兼容的来源（MIT / Apache-2.0 / BSD / ISC 等宽松许可；MPL-2.0 等弱著佐权需在 PR 说明）；**禁止**未经作者书面同意引入 GPL/AGPL/SSPL/BUSL 或其他限制商业再许可的代码或素材；第三方测试数据须注明来源与许可；
5. **AI 辅助披露**：如使用生成式 AI 实质性生成了代码/文档，请在 PR 描述中说明工具与范围，并确保内容原创、可维护、无许可证污染。

## 3. 代码与文档规范

- 遵循仓库现有风格：`cargo fmt --all`、`cargo clippy --workspace --all-targets -- -D warnings`；
- 架构分层由 `cargo xtask layering` 强制（L0–L6 单向依赖），不得破坏分层或新增未声明的内部依赖；
- 新功能/行为变更需补齐单元测试与口径文档（`docs/`），并保持 README 文档导航同步；
- 涉及 Swift 应用壳改动：`./apps/HGIS/scripts/build.sh` 与 `./apps/HGIS/scripts/test.sh` 必须通过；
- 涉及 GDAL 特性：`./packaging/check_gdal.sh` 需通过（首次构建内置 GDAL 较慢，请耐心等待）；
- 提交前本地验证：

```bash
cargo xtask ci
./apps/HGIS/scripts/test.sh        # 改动 Swift/FFI 时
./packaging/check_gdal.sh          # 改动 gdal 特性时
```

- 提交信息建议遵循 Conventional Commits 风格（如 `fix(render): ...`、`docs: ...`），说明“为什么”而非仅“做了什么”；
- 不要提交密钥、Token、个人隐私数据、大体积二进制文件或构建产物（`target/`、`build/`、`.build/` 已忽略）。

## 4. 审核与合并机制（重要）

- **唯一审核人**：项目作者 [@chao-a-chao](https://github.com/chao-a-chao) 拥有最终审核权与合并权。`CODEOWNERS` 将所有路径分配给作者，GitHub 分支保护规则要求合并前必须获得作者批准（详见 [GOVERNANCE.md](GOVERNANCE.md)）；
- **合并前条件**：
  1. CI 检查通过（clippy / nextest / 分层 / Swift 测试等）；
  2. 至少 1 个来自作者的批准（`Require review from Code Owners`）；
  3. 所有审查讨论已解决（Conversation resolved）；
  4. CLA 与 DCO 确认完成；
- **审核标准**：正确性、边界与错误处理、性能（大坐标/百万级数据与大文件场景）、可测试性、架构分层、许可证与文档完整性、可维护性；
- **审核结果**：作者可批准、要求修改、关闭或自行改写后合并；作者没有在特定时间内回复或合并的义务；
- **合并方式**：默认由作者使用 Squash merge 或 Rebase merge 合并，并可能调整提交信息/拆分提交；**其他贡献者不得自行合并 PR、不得直接向 `main` 推送**；
- **争议处理**：对审核意见有异议可在 PR 中讨论，但最终决定权归作者；请保持专业与尊重；
- **安全漏洞**：请勿公开提交 Issue，请通过 GitHub Security Advisories（仓库 Security → Report a vulnerability）私下报告，或通过作者 GitHub 主页所列联系渠道沟通。

## 5. 社区行为准则（精简）

- 尊重、专业、就事论事；禁止骚扰、歧视、人身攻击、恶意刷屏与发布违法内容；
- 作者有权删除不当内容并拒绝/关闭不符合本指南的 PR 或 Issue；
- 本指南的解释与修改权归项目作者所有。

## 6. 赞助与商业合作

- 欢迎通过 [SPONSORS.md](SPONSORS.md) 所述渠道赞助项目；
- 赞助是自愿支持，**不购买商业授权、不获得项目控制权或路线图否决权**；
- 如您需要在商业环境中使用 HGIS，请按 [COMMERCIAL-LICENSE.md](COMMERCIAL-LICENSE.md) 联系作者获取商业授权。

再次感谢您的贡献！
