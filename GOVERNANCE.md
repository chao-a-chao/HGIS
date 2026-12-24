# 项目治理与权限边界（Governance）

**版本：v1.0（2026-12-24）**

HGIS 采用**作者主导的单一维护者治理模式（Benevolent Dictator / Owner-Led）**：项目完全开源可见、欢迎社区参与贡献，但**最终决策权、合并权、发布权、许可与商业化权利始终保留在项目作者本人手中**。本文档明确各角色的权限与审核机制。

## 1. 角色与权限

| 角色 | 人员 | 权利 | 限制 |
| --- | --- | --- | --- |
| 项目作者 / 所有者（Owner） | [@chao-a-chao](https://github.com/chao-a-chao) | 最终架构与路线图决策；审核/批准/拒绝/合并 PR；直接维护 `main`；发布版本与标签；授予商业许可；商标与品牌管理；修改本治理文档与许可证 | 受本仓库对已发布版本已授予的非商业许可约束（已分发的副本仍可按原许可使用） |
| 维护者（Maintainer，如有） | 目前无；未来由作者书面指定 | 经作者明确书面授权后，可协助 Issue 分类、代码审阅、文档维护；在授权范围内处理 PR | **不自动获得合并权**：即使被列为审阅者，合并仍须作者批准；作者可随时撤销其权限；不得以项目名义签署商业授权 |
| 贡献者（Contributor） | 所有提交 PR/Issue 的开发者 | 保留其贡献的著作权；按 [CLA.md](CLA.md) 授权作者使用与再许可；在贡献者名单中获得署名 | 需遵守 [CONTRIBUTING.md](CONTRIBUTING.md)；无权要求合并、无权代表项目或授予商业许可 |
| 赞助者（Sponsor） | 个人或机构 | 自愿资金支持；按 [SPONSORS.md](SPONSORS.md) 获得非约束性的致谢与沟通渠道 | **不获得**所有权、控制权、治理投票权、路线图否决权、商业许可证或服务承诺（除非另签书面合同） |
| 使用者（User） | 遵循 [LICENSE](LICENSE) 的任何主体 | 在非商业许可范围内使用、修改、分发（需保留许可与 Required Notice） | 商业用途必须事先取得作者书面[商业授权](COMMERCIAL-LICENSE.md)；不得使用 HGIS 商标暗示官方背书 |

## 2. 最终决策权（保留事项）

以下事项**只能由作者本人**决定，任何贡献者、维护者、赞助者、社区投票或多数意见均不能替代或约束作者的决定：

1. 是否合并、改写、关闭或移除任何 Pull Request/贡献；
2. `main` 分支与版本标签（`v*`）的内容、发布节奏与发布渠道；
3. 项目架构、技术路线、路线图与优先级；
4. 许可证的选择、变更、双许可/商业许可的授予与定价；
5. 商标、Logo、项目名称与官方域名/账号的使用许可；
6. 维护者、合作者、赞助权益的指定、调整与撤销；
7. 是否接受赞助、捐赠、商业合作或收购/转让项目（项目转让时作者权利可由继受人承继，见 [CLA.md](CLA.md) 第 10 条）；
8. 对本治理文档、贡献指南、CLA 与商业授权政策的修订。

## 3. 审核机制（代码合并的唯一通道）

### 3.1 分支与合并保护（GitHub 配置）

`main` 分支受保护，规则如下（配置方法与命令见 [docs/14-开源许可证与治理方案.md](docs/14-开源许可证与治理方案.md)）：

- **Require a pull request before merging**：禁止任何人直接向 `main` 推送（含强制推送与删除保护）；作者可在紧急情况下以管理员权限绕过，但常规流程仍走 PR；
- **Require approvals: 1**；
- **Require review from Code Owners**：`.github/CODEOWNERS` 将 `*` 分配给 `@chao-a-chao`，因此任何 PR 必须获得作者本人批准；
- **Dismiss stale pull request approvals when new commits are pushed**：新提交会清除旧批准，防止“批准后偷改代码”；
- **Require conversation resolution before merging**：所有审查意见必须标记解决；
- **Block force pushes / deletions**；
- **Require status checks**（待 GitHub Actions CI 接入后启用；当前本地门禁为 `cargo xtask ci`、`./apps/HGIS/scripts/test.sh`）。

### 3.2 权限最小化

- 仓库成员除作者外**不授予 Write/Admin**；外部贡献者通过 Fork + PR 参与；
- 变更仅能通过 PR 进入 `main`；标签、Release 与 Packages 仅作者可创建；
- GitHub Actions 权限设为只读默认值，来自 Fork 的 PR 需作者批准后才能运行工作流，防止恶意脚本窃取凭据；
- 作者账号应启用 2FA（Passkey/安全密钥优先）；恢复码离线保存；
- 商业授权、合同、发票与 CLA 原件由作者单独存档，不放在公开仓库内。

### 3.3 贡献准入检查清单

作者在合并 PR 前逐项确认：

- [ ] PR 描述包含 CLA 同意声明（首次）与 DCO `Signed-off-by:`；
- [ ] CI 通过（fmt / clippy / nextest / layering；涉及 Swift/GDAL 时对应脚本通过）；
- [ ] 代码无 GPL/AGPL/SSPL 等与商业再许可冲突的第三方内容；
- [ ] 新增依赖许可证兼容（宽松许可或经作者确认的弱著佐权）；
- [ ] 测试、文档（`docs/` 口径文档）同步更新；
- [ ] 未引入密钥、隐私数据或不当品牌使用；
- [ ] 审查意见已解决，作者本人点击 Merge（Squash/Rebase）。

## 4. 贡献者权利保障（与作者控制权的平衡）

- 贡献者**保留**其贡献的著作权；作者不会将其声称为原创；
- CLA 仅授予使用、再许可与商业化所需的许可，不改变贡献者对其贡献的所有权；
- 作者在商业版本中仍保留贡献者致谢与版权声明（见 [CLA.md](CLA.md) 第 4 条）；
- 贡献者可在任何时候停止贡献；已授予的许可不可撤销（商业授权存续所必需）；
- 对贡献的修改、拆分或拒绝，作者应尽量在 PR 中说明原因，但无强制义务。

## 5. Fork、衍生版本与品牌边界

- 在遵守 [LICENSE](LICENSE)（非商业用途）与 [CLA.md](CLA.md) 的前提下，允许 Fork 与修改，用于非商业目的；
- Fork/衍生版本必须保留 `LICENSE`、`NOTICE` 中的 Required Notice 与版权声明，并明确标注“非官方版本”，不得使用 HGIS 名称/Logo 暗示与官方项目的关联或背书；
- 任何商业用途的 Fork、二次分发、SaaS 化或集成，均需事先取得作者商业授权（包括可能需要的商标有限许可）；
- 不得移除或规避许可证中的通知条款、专利防御条款与商业限制。

## 6. 治理变更

- 作者可随时更新本文件、[CONTRIBUTING.md](CONTRIBUTING.md)、[CLA.md](CLA.md)、[COMMERCIAL-LICENSE.md](COMMERCIAL-LICENSE.md) 与 [SPONSORS.md](SPONSORS.md)，变更通过提交记录公开可查；
- 对已分发版本已授予的许可不因后续变更而撤销（例如某个旧版本曾以更宽松条款发布，该版本副本仍受当时条款约束）；
- 作者如设立公司或转让项目，应通过书面文件明确承继 CLA 项下权利及商业授权合同，并保留贡献者署名与既有许可承诺。

## 7. 争议与沟通

- 技术争议在对应 Issue/PR 中公开讨论；作者拥有最终决定权；
- 商业授权、侵权投诉、隐私/安全问题请通过作者 GitHub 主页所列联系方式或仓库 Security Advisories 私下沟通；
- 本治理文档不构成任何明示或默示的合伙、代理、信托或雇佣关系。
