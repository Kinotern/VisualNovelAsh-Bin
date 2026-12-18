# GitHub Actions Windows 构建与存储控制

日期：2026-12-18

## 开发目标

使用公开仓库免费的标准 Windows 运行器，提交代码后自动检查编译与核心回归；完整发行构建由维护者手动触发。先记录方案，再实现工作流。本轮保留已有 CafeStella 修改，不修改游戏适配逻辑。

## 调查结论

- 仓库目前没有 GitHub Actions 工作流；Rust 版本由 rust-toolchain.toml 固定。
- scripts/build-release.ps1 会初始化本机 MSVC、指定国内 Rust 镜像并进入交互菜单，不直接用于云端。云端使用官方 Rust 下载源和标准运行器自带的 VS/Windows SDK。
- VNAB_SKIP_PLUGINS=1 配合 cargo --workspace 可以避免插件构建脚本再次启动 Cargo。
- FFmpeg 静态库已随源码提供，云端无需重新生成；GUI 着色器仍需要 Windows SDK 的 fxc。
- target 包含完整编译中间文件，体积过大，不适合作为本方案缓存。

## 实现计划

- [x] 自动检查：main 的 push 与发往 main 的 pull_request，使用 windows-2022；只改开发文档和 Markdown 时跳过。
- [x] cargo check --workspace --all-targets --locked，检查全部成员及测试目标能否编译；运行不依赖本机游戏资源的核心库单元测试。
- [x] 手动完整构建：仅 workflow_dispatch；cargo build --release --workspace --locked，复用现有 collect-dist.ps1 收集两个入口、全部插件、运行库和许可证。
- [x] 编译环境：使用固定 Rust 工具链，动态查找 MSVC 和 Windows SDK；CI 关闭调试信息和增量文件，保留 release 优化设置，限制并行作业数。
- [x] 仅缓存 Cargo registry/cache、registry/index 和 git/db；压缩包依赖缓存超过 512 MiB 时不保存；仅 main 成功运行写缓存，PR 只读取。
- [x] 自动任务不上传构建文件；手动任务仅上传单个 ZIP，限制不超过 200 MiB，保留 1 天，不缓存 target、工具链、registry/src、PDB 或游戏数据。
- [x] 两个流程各自取消同分支旧任务，并设置超时；只授予 contents: read，不自动发布 Release。
- [x] 本地检查 YAML、Actions 表达式与 PowerShell 语法，核对 Action 固定版本和参数；记录云端首次运行仍待验证。

## 使用与空间说明

公开仓库标准 Windows 运行器的计算不扣私有仓库计算额度。缓存和产物是另行管理的存储，不能将免费计算等同于任意存储免费。

依赖下载缓存仅减少下载，不保存编译结果，因此完整编译仍需要较长时间。512 MiB 是单条缓存上限；按锁文件区分的历史缓存会由 GitHub 按缓存策略回收，并非整个仓库缓存总量上限。产物每次最多 200 MiB、仅存 1 天，频繁手动构建仍需留意账户存储。

官方参考：
- https://docs.github.com/en/billing/concepts/product-billing/github-actions
- https://github.com/actions/cache
- https://github.com/actions/upload-artifact

## 验证记录

- actionlint 1.7.12：两份工作流均通过，包含 YAML、GitHub 上下文和 Action 参数校验。CARGO_HOME 在 Setup 步骤通过 RUNNER_TEMP 设置，再由 GITHUB_ENV 共享。
- PowerShell 语法解析：0 个错误。
- 空缓存与小缓存冒烟检查通过：空缓存跳过，小缓存允许保存；文件大小统计包含隐藏文件。
- MSVC/Windows SDK 探测与 GITHUB_ENV 环境导出通过，能定位非 C 盘的 VS 和 fxc；此项用桩替代 rustup 安装调用，没有改变本机工具链。
- 使用临时假 EXE/DLL 验证现有发行收集器，ZIP 中仅有预期的入口、lib、plugin 与三份说明/许可证，共 8 个假文件；未使用游戏资源。
- 核心四个库普通单元测试：Core 144、HCA 40、Model 35、PSB 15，共 234 通过、0 失败；4 个需要本机样本的 Core 测试保持忽略。预跑使用 release 配置复用现有依赖，云端使用 test 配置。
- 全部工作区与测试目标检查通过：cargo check --workspace --all-targets --locked --offline，退出码 0，用时 12 分 32 秒。采用与 CI 一致的两项并发、关闭 dev/test 调试信息与增量文件设置；云端不加 --offline，以允许首次下载依赖。此时间为本机首次该配置的检查耗时，不能等同于 GitHub 运行时长。
- GitHub 云端首次运行待提交并推送后验证；本地静态检查不等同于已在云端构建成功。

### 检查时发现的现有问题

- 全仓库 rustfmt 检查目前存在历史格式差异（包括 HCA 移植代码），本轮不大面积重排；暂不把全仓格式检查作为 CI 阻断项。
- 核心回归预跑发现 vnab-hca 的文件 API 测试使用 tempfile，但 Cargo.toml 未声明该测试依赖。已补上 dev-dependencies 并同步 Cargo.lock；锁文件只新增 HCA 到已存在 tempfile 包的一条依赖关系，没有升级其他依赖，修复后四个核心库普通测试均通过。

## 后续操作

1. 提交并推送到 main 后，自动检查开始执行。
2. 在仓库 Actions 页面选择“Windows 手动完整构建”，点击 Run workflow 并选择分支。
3. 完成后在该次任务的 Artifacts 下载带提交短哈希的 ZIP；摘要中记录文件大小和 SHA256。
4. 产物 1 天后自动过期，需要时重新手动构建；不自动创建标签或 Release。
