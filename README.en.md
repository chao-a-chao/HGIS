# HGIS · Native macOS ArcMap Recreation (working title)

> Goal: recreate the functional surface of **ArcMap 10.8.2** on macOS (Apple Silicon first) — mapping, editing, geoprocessing, spatial analysis extensions, 3D and scripting — with native feel, GPU rendering and smooth interaction on large data.

[简体中文](README.md) | **English**

## Why now

- Esri officially retired **ArcGIS Desktop (ArcMap / ArcCatalog / ArcScene / ArcGlobe)** on **2026-03-01**, while many existing projects, teaching materials and industry workflows still depend on ArcMap workflows and tool semantics.
- On the open-source side, **RustGIS** (opengeos, Apache-2.0) validates the "pure Rust engine + command registry + single binary" path, but targets lightweight desktop GIS: egui UI, no full PROJ, shallow editing, limited 3D and no in-app Python window.
- macOS has lacked a native "ArcMap-class" replacement: QGIS works but is not native and feels heavy to start and use; ArcGIS Pro is Windows-only.

## Core decisions (TL;DR)

| Area | Decision |
| --- | --- |
| Architecture | **Rust core engine (layered workspace) + SwiftUI/AppKit native shell + Metal rendering**, bridged with UniFFI |
| Why not pure Rust UI | Native feel, vibrancy, IME/trackpad/system integration; Rust handles heavy computation |
| Why not Tauri/Web | WebGL cannot match Metal for tens of millions of features, memory and print-grade export; UI would not be native |
| Rendering | Custom **wgpu (Metal backend) scene compiler**: tiled LOD, screen-space simplification, instanced symbols, SDF text, GPU raster stretch; unified DisplayList to Metal / PDF / SVG |
| Data | **GeoArrow columnar memory model**; native fast paths (SHP/GPKG/GeoJSON/Parquet/GeoTIFF/LAS/tiles) + **GDAL compatibility layer** for 200+ formats; **full PROJ** (CGCS2000, Gauss-Krüger, local CRS, vertical CRS) |
| Editing | Command-based transactions + unified Undo/Redo + snapping/topology/COGO/linear referencing + custom **branch versioning** (SQLite/PostGIS multi-user) |
| Geoprocessing | Tool definition DSL + DAG execution engine; UI / CLI / ModelBuilder / Python / MCP / AI share one command set; **embedded CPython + arcpy compatibility layer** |
| Roadmap | Phase 0 foundation → Phase 1 mapping MVP → Phase 2 editing + core GP → Phase 3 extensions → Phase 4 enterprise & 1.0 |
| Honest boundaries | No direct MXD binary read/write (migration tool provided); ArcObjects/.NET Add-ins incompatible; SDE protocol incompatible (PostGIS alternative); FGDB writing is a long-term experiment |

## Documentation

| Document | Contents |
| --- | --- |
| [docs/01-功能梳理.md](docs/01-功能梳理.md) | Full ArcMap 10.8.2 feature inventory (~1,000+ tools), implementation approach, difficulty/priority, non-goals, RustGIS comparison |
| [docs/02-技术路线.md](docs/02-技术路线.md) | Overall architecture, technology choices, rendering/data/editing/GP/FFI design, performance engineering, milestones and risks |
| [docs/03-开发计划.md](docs/03-开发计划.md) | Execution plan: 193 tasks / 46 Epics / 5 phases, dependencies, critical path and task protocol |
| [docs/14-开源许可证与治理方案.md](docs/14-开源许可证与治理方案.md) | License and governance (source-available / non-commercial + commercial dual licensing) |
| [docs/15-新人贡献指南.md](docs/15-新人贡献指南.md) | Getting started from zero to first PR: environment, repository map, checks and FAQ |
| [docs/16-GitHub社区配置与Good-First-Issues.md](docs/16-GitHub社区配置与Good-First-Issues.md) | Labels, Project board, beginner tasks and issue templates |
| [docs/17-可扩展架构与长期演进规划.md](docs/17-可扩展架构与长期演进规划.md) | Extensible architecture, stable ports and evolution roadmap |
| [docs/18-团队任务分配与代码质量把控.md](docs/18-团队任务分配与代码质量把控.md) | Roles, task allocation, definition of done and review checklist |
| [plan/backlog.yaml](plan/backlog.yaml) | Machine-readable task backlog (single source of truth) |
| [plan/progress.md](plan/progress.md) | Progress board generated from the backlog |
| [plan/automation-prompt.md](plan/automation-prompt.md) | Scheduled task prompts and breakdown workflow |

## Planned code structure

```
HGIS/
├── crates/                     # Rust workspace (strict one-way layering enforced by xtask)
│   ├── hgis-geom/              # L0 coordinates, geometry, geodesy, projection (PROJ)
│   ├── hgis-data/              # L1 data model, format providers, raster, indexes, SQL
│   ├── hgis-map/               # L2 layers, symbols, labeling, layout, tiles
│   ├── hgis-analysis/          # L2 vector/raster/network/3D/geostatistics algorithms
│   ├── hgis-render/            # L3 scene compilation, LOD, wgpu renderer, DisplayList
│   ├── hgis-gp/                # L4 tool registry, execution engine, ModelBuilder
│   ├── hgis-engine/            # L5 Session, commands, Undo, versioning, events
│   ├── hgis-ffi/               # UniFFI export
│   ├── hgis-cli/ hgis-mcp/ hgis-python/
├── apps/HGIS/                  # SwiftUI + AppKit application
├── xtask/  tests/  docs/  packaging/
```

## License, contribution and commercial licensing

> This project uses a **source-available + commercial dual license**, not an OSI permissive open-source license: source is public to read, free for non-commercial use, and community PRs are welcome, but **any commercial use requires prior written permission from the author**. All merges require the author's review and approval.

| Topic | Description | Documents |
| --- | --- | --- |
| Community license | **PolyForm Noncommercial License 1.0.0**: non-commercial use only; keep license and `Required Notice` when distributing | [LICENSE](LICENSE) · [NOTICE](NOTICE) |
| Commercial license | Enterprise internal use, SaaS, customer delivery, commercial integration, paid training, OEM redistribution require prior written permission | [COMMERCIAL-LICENSE.md](COMMERCIAL-LICENSE.md) |
| Contribution & CLA | Issues/PRs welcome; contributors keep copyright and grant the author a CLA v1.0 license including commercial sublicensing; DCO `Signed-off-by` required; author reviews before merge | [CONTRIBUTING.md](CONTRIBUTING.md) · [CLA.md](CLA.md) · [CONTRIBUTORS.md](CONTRIBUTORS.md) |
| Getting started | From zero to first PR in 30 minutes; start with `good first issue` tasks | [docs/15](docs/15-新人贡献指南.md) · [docs/16](docs/16-GitHub社区配置与Good-First-Issues.md) · `./scripts/bootstrap.sh` |
| Governance | Author retains final decision, merge, release, license, roadmap and trademark control | [GOVERNANCE.md](GOVERNANCE.md) |
| Sponsorship | Sponsorship is welcome for development and infrastructure; it does not grant commercial licensing, control or SLA | [SPONSORS.md](SPONSORS.md) |

**Permission boundary in one sentence**: anyone may read, use non-commercially, submit PRs and sponsor; **only the author can merge, publish, change the license/roadmap and grant commercial licenses**.

## Next steps

The execution plan is ready: use `plan/backlog.yaml` (193 tasks) and fetch the next task with `ruby plan/tools/plan.rb next`; follow `plan/automation-prompt.md` for scheduled runs. Each phase ends with acceptance gates (see section 8 of [docs/03-开发计划.md](docs/03-开发计划.md)).
