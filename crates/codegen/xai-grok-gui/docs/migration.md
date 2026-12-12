# Agent Desktop v1.4.0 迁移设计

## 源码调研

Agent Desktop 把 CLI 命令解析与 JSON 输出放在 `src/`，把命令语义、快照引用、事件、会话和错误分类放在 `crates/core/`。核心通过 `PlatformAdapter` 交给 macOS Accessibility、Windows UI Automation 或 Linux AT-SPI 实现。三套平台源码的入口由编译目标选择。macOS 和 Linux 剪贴板依赖与 CLI 相邻的辅助程序。C ABI、VM provider、技能和夹具随固定版本源码保存。

Grok Build 使用 `ToolRegistry` 注册本地工具，用类型化工具输入和权限规则执行工具调用。Agent Desktop 的进程入口负责系统资源、stdin、JSON、图像和退出码。macOS 权限指引、光标渲染和 VM provider 还依赖重新执行当前程序。

## 迁移结构

- 在 `crates/codegen/xai-grok-gui` 下存放 Agent Desktop v1.4.0 的 Rust 源码、Grok 桌面集成、测试和合约。基线提交为 `43d839c`。
- `xai-grok-gui` 是 Grok Build workspace 的包。Grok 二进制链接它的 Rust 库，按目标 OS 选择对应后端。相邻的剪贴板助手也由 Cargo 从源码编译。
- 在本地 Grok 工具目录中注册 `computer_use`。工具接收原样的 argv 和可选 stdin，并运行同一构建产物的 `desktop` 入口。子进程保留每次调用的生命周期、取消能力、结构化响应和截图内容。
- 活跃技能放在仓库的 `.grok/skills/desktop-computer-use/`。内置 Agent Desktop 技能由原源码编译并通过同一原生工具提供。
- 独立上游工作区保留测试入口、C ABI 和固定依赖。Grok 侧集成只调整连接点，桌面引用和会话由上游核心负责。

## 审查和验收

主入口需要保留平台辅助进程的环境协议、退出码和可执行文件身份。Grok 工具调用使用 Desktop 权限类别，参数逐项传递。原生结果需要区分 JSON 错误、文本帮助和截图图像。各系统构建只链接对应平台后端。

验收包括 Grok workspace 的源码构建、ToolRegistry 分发、CLI 状态和技能调用、错误与权限分类、相邻辅助程序，以及隔离桌面的读取与操作。用独立上游工作区测试依赖原目录结构的契约和平台代码。
