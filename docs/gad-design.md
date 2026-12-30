# 在 Yeah 中实现 GAD 目标感知动态协作

基于 Yeah `1e4e3513` 和 [GAD 论文 v1，第 4 节与附录 B、C](https://arxiv.org/pdf/2610.39193#page=5)。当前实现为实验功能，默认关闭。下文先说明实际用法，随后保留架构决策、设计目标和验收路线。

## 使用方法

使用包含本次改动的源码构建客户端。在 `~/.grok/config.toml` 启用 GAD 并重启。根会话需要启用子代理、Task、general-purpose 和本地读取能力。无需启用 SMAT。

```toml
[subagents.gad]
enabled = true
max_active = 3
max_attempts = 256
max_nodes = 64
max_depth = 8
max_children = 4
max_routes = 3
```

```text
/gad start --read-only 调查 /smat status 的命令解析与输出路径，引用源码并核对隐私边界
/gad status
/gad graph
/gad stop
/gad resume <运行 ID>
/gad start 给参数解析增加空输入检查和回归测试，运行现有测试验证
/gad start 实现需求 @req.md
/gad start --isolated 实现需求 @req.md
/gad start --isolated 分别实现参数解析和文档更新，合并后运行解析测试，交付补丁
```

- 一次只启动一个运行。`stop` 为终态，`resume` 只能恢复同一会话、目录和限额下被中断或暂停的运行。检查点在会话私有目录 `gad/<运行 ID>/state.json`，权限只能收窄。若存在未确认的写入或命令，系统会拒绝自动重放，需要先核对工作区。
- 默认模式下只有根节点可以按现有授权写文件、执行前台命令。修改立即生效，停止不会撤销。子节点和计划模式只读。检查命令走原生工具审批和沙箱，语义审查员使用独立的无工具会话。验收失败返回原节点，模型自然结束两次仍未提交验收将返回 Partial。
- 每次派发一个执行者、检查命令或审查员都消耗一次尝试。每次运行最多调用模型 2,000 次。工具调用继续计数，暂时停用 1,000 次上限。设置 `max_nodes = 1` 可以只运行根节点和验收流程。
- 验收版本使用受 Git 跟踪及未被忽略的文件内容。大仓库扫描有额外开销。检测到外部变更会保守地暂停并使图上的旧验收失效，尚未按文件精确重开受影响的分支。测试若生成未忽略的输出文件也可能触发暂停。共享工作区没有进程级写锁，运行时应避免另一个客户端同时修改相同项目。
- 证据以脱敏、限长摘要存入检查点，不能替代完整构建日志。

### 按文件拆解

新运行的目标包含工作区内可访问的文件引用（例如 `@req.md`）时，根节点首先以只读 `planner` 身份读取引用文件。它必须引用每份文件的读取证据，单独提交 `gad_control decompose`。默认一次拆成 2 至 4 个子任务。提交超限、缺少证据或把控制操作与其他工具放在一起时，根节点仍处于只读阶段，需要修正后重试。无法完成拆解时可以报告阻塞。

在 `/gad graph` 中可以查看子节点和依赖关系。根节点释放执行槽后，无依赖的子节点可同时运行，数量受 `max_active` 限制。默认模式下子节点负责分析、设计和验收方案，随后由根节点实现。需要多个子节点分别写代码时使用 `--isolated`。当 `max_children = 1` 或只剩一个可分配节点时允许拆出一个子节点，`max_nodes = 1` 则关闭拆解。未引用文件的目标继续由模型按需拆解。

### Worker 点对点通信

同一 GAD 运行中的工作节点通过 `gad_control` 交流，无需开启 SMAT。先用 `list` 查找可联系的节点，再将消息发送到稳定的节点 ID。以下是两个工作节点之间的示例，每行单独调用一次工具。

调用时应显式填写 `op`。如果模型遗漏了 `op`，宿主会在工具校验前尝试补全能唯一识别的操作。例如只有 `target` 和 `body` 的合法消息会补成 `send`。空对象无法区分 `list` 和 `inbox`，仅有 `reason` 也无法区分 `yield` 和 `abandon`。这类调用仍需带上 `op` 重试。宿主不会改写已提供的 `op`，也不会移除冲突字段。

| 节点 | 工具参数 |
| --- | --- |
| N1 | `{"op":"list"}` |
| N1 | `{"op":"send","target":"N2","body":"请确认分页参数名称"}` |
| N1 | `{"op":"inbox"}` |
| N1 | `{"op":"wait","reason":"等待分页参数","seen_signal_seq":0,"timeout_s":60}` |
| N2 | `{"op":"inbox"}` |
| N2 | `{"op":"send","target":"N1","body":"接口使用 page 和 page_size"}` |

`seen_signal_seq` 使用最近一次收件箱返回的值。新消息到达时，运行中的接收者会在下一轮得到提醒，等待中的接收者会重新进入调度。等待会让出执行槽，超时也会唤醒，因此上例在 `max_active = 1` 时仍可运行。唤醒不会越过依赖检查。仅在对方能独立推进时等待，避免互相等待。

收件箱和读取位置随检查点保存。私信正文保存在本地检查点中，`/gad graph` 只展示未读标记、信号序号和唤醒时间等状态。私信不能替代本地工具证据，也不会同步隔离副本的文件。检查程序和审查员没有通信工具。

### M4 隔离写入

在 Git 工作树根目录使用 `--isolated`。它与 `--read-only` 互斥，要求会话具备读、编辑或写入、前台执行权限，会话存储目录须位于仓库之外。每次派发使用独立副本，包含已跟踪普通文件的当前内容和已有未提交修改。用 `@` 明确引用的未跟踪普通文件可作为输入，合并和导出会拒绝针对这些文件的修改。其他未跟踪文件、符号链接、子模块以及受保护路径（如 `.env`）不进入副本。单文件上限为 32 MiB。

1. [隔离调度](../crates/codegen/xai-grok-shell/src/session/gad/isolation.rs) 为同一条路线上的独立任务分配可并行写入的副本。工作节点只能用文件工具，按相对路径编辑。依赖节点从父版本出发，只叠加已验收的前置任务及其传递依赖。
2. 父节点等整条路线通过后，按依赖顺序串行三方合并。每个补丁都相对其输入版本生成。阻塞路线不合并，冲突时保留 `integration/node-<节点 ID>.patch` 并返回 `Partial`。合并改变版本后，父节点必须重新取证。检查点记录树 ID，恢复时不重复合并，原仓库基线发生变化则拒绝恢复。
3. 根节点在合并后的版本上提交检查清单。每条命令走原生审批，在全新副本运行。文件写入限制依赖 macOS 的 `sandbox-exec` 或 Linux 的 `/usr/bin/bwrap`，缺少支持时无法通过验收。检查应避免改写输入或生成未忽略的文件，构建缓存需使用可写的副本内路径。检查输出文件不会进入补丁。
4. 机械检查、独立语义审查、基线和补丁回放校验均通过后，`/gad status` 给出 `gad/<运行 ID>/integration/candidate.patch` 的完整路径。原工作树和索引保持不变。可在原仓库用 `git apply --check <补丁路径>` 预检。若补丁与现有未跟踪文件碰撞、无法回放或没有实际变更，运行不会报告成功。

主要实现包括 [驱动与权限](../crates/codegen/xai-grok-shell/src/session/gad.rs)、[执行图](../crates/codegen/xai-grok-shell/src/session/gad/state.rs)、[上下文](../crates/codegen/xai-grok-shell/src/session/gad/context.rs)、[验证器](../crates/codegen/xai-grok-shell/src/session/gad/verify.rs)、[工作区版本](../crates/codegen/xai-grok-shell/src/session/gad/workspace.rs)、[控制工具](../crates/codegen/xai-grok-tools/src/implementations/grok_build/gad.rs) 和 [回环测试](../crates/codegen/xai-grok-shell/src/agent/subagent/gad_e2e.rs)。

执行 `cargo test -p xai-grok-shell -p xai-grok-tools -p xai-grok-agent --lib -- gad smat` 运行相关回归测试。原生回环用例在本机监听临时端口，使用脚本模拟模型回复，实际执行临时目录中的文件操作与前台检查，不需要模型服务。

## 1. 架构决策

在 `xai-grok-shell` 的根会话中增加可选的 `session::gad`。**持久化的是任务节点，子代理只是节点的一次执行尝试。** 一个节点可以由多个先后启动的子会话完成。一个子会话退出，最多说明本次尝试结束。只有控制器核对证据、验收条件和工作区版本后，才能把节点设为 `Verified`。只有根节点通过才能报告成功。

建议第一版交付**并行只读子任务、根节点串行写入、独立验收**。这样能在现有工作区里完成编码任务，先验证动态拆解和信息共享的价值。代价是两个实现子任务暂时不能并行改文件。后续根据评测结果再开放子节点写入。

### 与现有能力的分工

| Yeah 已有能力 | 可以复用 | 应保留的语义边界 |
| --- | --- | --- |
| [SMAT 驱动](../crates/codegen/xai-grok-shell/src/session/smat.rs) 与 [成员状态](../crates/codegen/xai-grok-shell/src/session/smat/state.rs) | 原生子会话、工具通道、取消、原子检查点和释放执行槽的做法 | `Run::tick` 看成员交付、遗留事项和未决交接。GAD 看根目标验收。不要把成员、认领或退场直接映射成已验证节点 |
| [原生 Task 后端](../crates/codegen/xai-grok-tools/src/implementations/grok_build/task/backend.rs) 与 [请求类型](../crates/codegen/xai-grok-tools/src/implementations/grok_build/task/types.rs) | `ChannelBackend`、`SubagentRequest`、私有会话与取消令牌 | 只负责执行。调度图和验收结果由 GAD 持有 |
| [目标审查](../crates/codegen/xai-grok-shell/src/session/goal_classifier.rs) 与 [证据包](../crates/codegen/xai-grok-shell/src/session/goal_classifier/evidence.rs) | 变更采集、脱敏、独立审查和模拟审查员测试 | 现有审查围绕会话目标和反驳意见。GAD 需要每条条件的正向证据，不能仅凭未发现反例或终止文本放行 |
| [Workflow](../crates/codegen/xai-workflow/src/engine.rs) 与 [Journal](../crates/codegen/xai-workflow/src/journal.rs) | 参考已有调用记录、预算和恢复边界 | 首版不要求用户编写 Rhai 脚本，也不把动态扩图、权限、验收分别交给两套调度器 |

选择进程内模块，沿用 Rust、Tokio、Serde 和会话私有目录。只修改 SMAT 提示词无法强制阻断未验收依赖。单独部署调度服务则要再解决权限委托、工作区访问和跨进程恢复，现阶段没有这样的需求。

## 2. 入口与用户可见行为

建议在 `[subagents.gad]` 下增加默认关闭的 `enabled`。首次开启后，沿用根会话 Task 可用性检查，并确认 `general-purpose` 可用。命令设计如下。

| 命令 | 语义 |
| --- | --- |
| `/gad start <目标>` | 创建根节点，默认只有根执行者可在根权限内写入和运行前台命令 |
| `/gad start --read-only <目标>` | 所有执行者只能读取、列目录、搜索。计划模式强制此限制 |
| `/gad start --isolated <目标>` | 工作节点可在私有副本中编辑，根节点复验后导出补丁 |
| `/gad status`、`/gad graph` | 前者显示当前目标、阻塞原因、预算和最近驳回项，后者显示节点、路线、依赖、版本与证据 ID |
| `/gad stop`、`/gad resume <run-id>` | 停止为终态。恢复只针对同一会话、同一工作区内被中断或可恢复暂停的运行 |

首版每个根会话只运行一个 GAD。让 GAD、SMAT 和正在自动推进的 `/goal` 在启动两端做互斥检查。允许状态查询和普通对话。写入窗口内拒绝该会话其他写工具、终端和可写子任务并解释原因。启动时已有无法协调的可写任务，拒绝进入写模式。不能仅靠 `is_busy()` 排除并发写入，外部进程和另一个根会话仍可能修改文件。

### 以 Yeah 自身的开发需求为例

假设用户要求「给 `/smat status` 增加 `--json`，原文本输出保持兼容，不暴露成员私信正文」。这是演示用例。

1. 根节点 R 先读取 [slash_exec.rs](../crates/codegen/xai-grok-shell/src/session/acp_session_impl/slash_exec.rs) 和 [smat.rs](../crates/codegen/xai-grok-shell/src/session/smat.rs)。宿主生成 E1、E2，表明当前入口精确匹配 `status`，且 `Host::inspect` 返回字符串。
2. R 引用 E1、E2 提出一条路线。A 调查命令解析与兼容测试，B 检查 `Run` 中哪些字段可公开。C 依赖 A、B，产出覆盖现有文本输出、JSON 字段和敏感信息的测试用例清单。三个子节点都只读。
3. A、B 可并行，A 自称完成时 C 仍等待。B 如果只写「直接序列化 Run」，审查员会要求列出允许字段并指出私信泄露风险。只重新派发 B。A、B 都验收后，C 自动得到它们的结论和证据引用。
4. C 通过后，R 重新获得执行槽，按清单修改命令和输出，增加回归测试。子任务提供的是对初始快照的调查结论，最终交付仍需在修改后的代码上检查。
5. 假如测试仅断言 JSON 可解析，审查员驳回「不暴露私信正文」这一项。R 增加含唯一私信标记的样例，断言该标记不会出现在结果中，并重跑相关检查。只有根验收覆盖全部原始要求才结束。

| 时刻 | R | A | B | C | 控制器动作 |
| --- | --- | --- | --- | --- | --- |
| 调查后 | Waiting | Ready | Ready | Waiting | 释放 R 的槽位，派发 A、B |
| B 被驳回 | Waiting | Verified | Ready | Waiting | 将缺失条件和证据要求交给 B |
| B 修复后 | Waiting | Verified | Verified | Ready | 向 C 注入 A、B 已验收产物 |
| C 通过 | Ready | Verified | Verified | Verified | 唤回 R，尚未完成 |
| 根测试通过但证据不足 | Ready | Verified | Verified | Verified | 将缺失的隐私用例反馈给 R |
| 根复验通过 | Verified | Verified | Verified | Verified | 提交最终报告，列明检查和对应版本 |

若最初调查发现任务足够简单，R 可直接执行并验收，整次运行只有一个图节点。

## 3. 代码落点与数据所有权

用户经 ACP 命令进入 `SessionActor`。根会话持有 `gad::Host`，后台 `Driver` 通过已有子代理协调器调用模型和本地工具。文件与终端操作继续走当前审批、Hook 和沙箱。模型、工作区内容和工具输出都可能出错，不能直接改变调度状态。

下表的 Rust 路径相对于 `crates/codegen/`，新增文件按职责列出，首版无需新增 crate。

| 模块 | 持有的数据和职责 | 调用与依赖方向 |
| --- | --- | --- |
| `xai-grok-shell/src/session/gad.rs` | Host 持有只读视图、活动子会话映射和取消令牌。Driver 独占运行状态、预算和检查点写权 | 接收 ACP 请求与子会话事件，调用 state、context、verify 和原生后端 |
| `session/gad/state.rs` | 纯 Rust 图状态、路线、动作回执和状态转换 | 输入事件，返回待执行动作。不能直接启动模型、执行命令或写磁盘 |
| `session/gad/context.rs` | 按节点投影上下文，筛选和检索产物 | 只读图及证据。检索命中不改变依赖和完成状态 |
| `session/gad/verify.rs` | 检查要求、逐项审查结果和缺口 | 从当前快照生成检查请求和审查包，校验返回值。由 Driver 发起实际执行和提交状态 |
| `xai-grok-tools/src/implementations/grok_build/gad.rs` | 一个 `gad_control` 工具的参数、响应和宿主通道 | 仅向当前激活的 Driver 发送请求，tools 不反向依赖 shell，不持有图 |
| `xai-grok-agent/src/builder.rs` 与 shell 的会话重建路径 | 注册角色允许的工具集合 | 接收宿主授予的角色和能力。普通 Task、SMAT、Workflow 看不到 GAD 工具 |

### 必须一起接通的原生路径

| 接入位置 | 拟议变更 |
| --- | --- |
| [配置](../crates/codegen/xai-grok-shell/src/config/mod.rs)、[配置传递](../crates/codegen/xai-grok-shell/src/agent/config.rs)、[根会话创建](../crates/codegen/xai-grok-shell/src/agent/mvp_agent/agent_ops.rs) | 按 SMAT 配置传递路径单独注入 GAD Host，关闭时不创建运行目录 |
| [命令定义](../crates/codegen/xai-grok-shell/src/session/slash_commands.rs)、[可用性与忙状态](../crates/codegen/xai-grok-shell/src/session/acp_session.rs)、[命令执行](../crates/codegen/xai-grok-shell/src/session/acp_session_impl/slash_exec.rs) | 参考 `smat_command` 构造 `ChannelBackend::for_session`，用 `spawn_local` 驱动，最终报告只发一次。同步接入 [取消](../crates/codegen/xai-grok-shell/src/session/acp_session_impl/cancel.rs) 与 [会话退出](../crates/codegen/xai-grok-shell/src/session/acp_session_impl/run_loop.rs) |
| [子代理归属](../crates/codegen/xai-grok-tools/src/implementations/grok_build/task/types.rs)、[派发检查](../crates/codegen/xai-grok-tools/src/implementations/grok_build/task/coordinator/spawn.rs)、[子会话创建](../crates/codegen/xai-grok-shell/src/agent/subagent/handle_request.rs) | 增加 `SubagentOwner::Gad { run_id, node_id, generation, role }`。沿用私有会话语义，另补 SMAT 专有分支未覆盖的取消、嵌套派发、冷恢复和归属校验。禁止普通 Task 恢复 GAD 私有会话 |
| [ToolContext](../crates/codegen/xai-grok-shell/src/tools/tool_context.rs)、[子会话传递](../crates/codegen/xai-grok-shell/src/agent/mvp_agent/subagent_spawn.rs)、[工具构建](../crates/codegen/xai-grok-agent/src/builder.rs)、[重建](../crates/codegen/xai-grok-shell/src/session/agent_rebuild.rs) | 宿主按子会话 ID 查找 Activation，核对根会话、角色、代次和工作区。首次构建和重建使用相同白名单。无有效绑定时拒绝派发，不回退到通用工具集 |
| [工具执行](../crates/codegen/xai-grok-shell/src/session/acp_session_impl/tool_calls.rs)、[模型回合](../crates/codegen/xai-grok-shell/src/session/acp_session_impl/turn.rs) | 最终参数经过 Hook 改写后再次校验。捕获真实结果并回传证据 ID。禁用未授权的 hosted tools。在拆解、验收、阻塞获准后写回工具结果并结束当前尝试，不能让等待中的父任务占着并发槽 |

GAD 与 SMAT 共用路径检查、权限计算、[收件箱](../crates/codegen/xai-grok-shell/src/session/smat/state.rs) 和唤醒计时器。GAD 通过自己的 `gad_control` 通道绑定节点身份，仍由依赖图控制任务调度和验收。

## 4. 执行图和控制协议

### 最小持久状态

| 对象 | 关键内容 |
| --- | --- |
| Run | 运行 ID、根会话、原始指令、规范化 cwd、初始工具范围、限制与已用预算、图版本、运行状态 |
| Node | 稳定 ID、目标、带 ID 的验收项、前置依赖、路线、状态、执行代次、反馈、验收版本 |
| Route | 父节点、同一次拆解产生的子节点集合、路线状态与失败原因。父子边与结果依赖边分开保存 |
| Attempt | 节点 ID、代次、角色、子会话 ID、输入版本、在途调用与结束原因。角色分执行、机械检查和语义审查 |
| Evidence | 宿主 ID、来源节点与代次、调用 ID、实际工具和参数摘要、结果、时间、工作区快照与受限原文引用 |
| Artifact | 结论、证据引用、来源、可见范围、可信状态、适用版本。存入运行内结果集合，首版按标签和文本检索 |

原始指令和父节点的完整目标不可被拆解覆盖。根节点始终含「满足完整原始请求」这一验收项，明确的用户要求逐条保留。Worker 可补充检查，不能删除或降低原有条件。

### 模型如何行动

沿用 Yeah 原生工具调用，论文的 `RUN` 映射到已有读、写、搜索和前台终端工具。额外暴露一个 `gad_control`，用带 `op` 的 Serde 枚举校验参数。所有身份信息来自宿主绑定的通道。

| 操作 | 输入与控制器行为 |
| --- | --- |
| `decompose` | 引用已提交的本节点执行证据，提交局部 ID、目标、验收项和依赖。控制器一次性校验并提交整条路线，失败返回具体原因且不改图 |
| `publish`、`search` | 发布有来源的观察或假设，检索当前运行可见的产物。模型不能发布已验证状态 |
| `list`、`send` | 列出当前路线中的节点和可联系状态。按 `target` 发送 `body`，发送者由宿主绑定，禁止发给自己、已关闭节点和审查中的节点 |
| `inbox` | 读取本节点消息和信号，可用上次返回的 `read_through` 设置 `after_id`，不能跳过未读消息 |
| `wait`、`wake` | 等待需要 `reason`、`timeout_s` 和 `seen_signal_seq`。显式唤醒使用 `target`、`reason` 和可选 `refs`。等待、验收和报告阻塞前须先读完未读消息 |
| `verify` | 声明候选结果，按验收项提交证据和待运行检查。成功受理仅表示进入验证流程 |
| `abandon`、`block`、`yield` | 分别放弃当前方法、凭证据声明当前路线受阻、让出执行槽。三者都不产生成功状态 |

允许一条 `gad_control list` 或 `gad_control inbox` 与只读的 `read_file`、`list_dir`、`grep` 同批执行。其余控制操作必须单独提交。混合写入、验收或多条控制操作的批次在派发前整体拒绝。

子节点的目标和验收条件应能通过检查文件独立验证。只有根节点 R 可以在 `verify` 里提交 `checks`，并负责集成后的构建、类型检查和测试。若子节点的验收条件明确要求命令输出，子节点应引用当前证据并报告 `block`，由根节点重新规划。未执行的检查不能标记为通过。

`evidence_steps` 只填本节点工具返回的编号。例如看到 `[GAD evidence E1]` 时填写 `["E1"]`，说明文字放在 `reason`、`description` 或 `summary`。混合提交时，旧版本编号只记在回执的 `historical_evidence_steps` 字段中。拆解、发布、阻塞和验收都需要当前版本的证据，验收还需要至少一条成功记录。其他节点的编号和未知编号会导致整次提交被拒绝。

### 控制器的六条规则

1. **先执行再拆解。** 至少引用一条本节点真实环境操作记录。拒绝虚构、跨节点、未完成的引用，拒绝空目标、空验收、未知依赖、自依赖和超限。规则只能证明证据存在，无法证明拆解一定必要。
2. **扩图原子化。** 先解析局部 ID 和已有节点，再对父子边与依赖边的并集做环检测。首版只复用契约、依赖、可见范围和适用版本一致的节点。相似文本只用于检索。任何一处失败均保留原图。
3. **依赖驱动调度。** 仅派发从根仍需要、前置结果有效且状态为 Ready 的节点。优先让验收和父节点整合获得槽位，同优先级按就绪顺序。先持久化派发代次，再启动子会话。等待时释放槽位，单槽也能递归完成。
4. **路线内全通过，路线间任选其一。** 同一路线所有子节点都 Verified，且父节点自身依赖满足，父节点才回到 Ready。首版串行尝试替代路线。所有路线受阻后回到父节点选择新方法。只停止已无任何活跃路径需要的工作，共享依赖继续执行。
5. **失败分类。** 验收不通过时原节点携带缺口回到 Ready。基础设施不可用时暂停或有限重试。自然退场但未请求验收属于未完成尝试。无 Ready 节点时先等在途任务和验证返回，确实无进展或预算耗尽才报告 Partial。
6. **先保存再确认。** Driver 独占写入。按运行、节点、代次、调用 ID 保存控制动作回执，重复请求返回同一结果，参数冲突拒绝。晚到的旧代次消息不能修改新状态。持久化失败立即停止新派发，不回复成功。

节点沿用论文的 Ready、Active、Waiting、Verified。验收阶段作为 Waiting 的原因单独记录，避免 Worker 和验证器同时修改一个节点。运行层另有 Running、Paused、Interrupted、Succeeded、Partial、Cancelled 和 Failed，后四种为终态。

### 一次拆解怎样交还执行槽

以并发上限为 1 的环境为例。R 的第 1 次执行通过通道提交拆解。Driver 落盘路线和回执，把 R 标为 Waiting，立即回复「已受理」，同时禁止这次执行发出后续工具调用。子会话写回工具结果后退出，Driver 收到结束事件才释放物理槽位并派发 A。若等 A 完成后才回复 R，会产生单槽死锁。最后一个子节点验收通过后，以新的代次和子会话重建 R。旧会话的完成事件只能归还它自己的槽位，不能覆盖 R 的新状态。验收请求使用相同的交还过程。

## 5. 上下文、证据与验收

**上下文按节点重建。** 每次调度都携带原始指令、局部目标、逐项验收、父节点和路线摘要、最近本地记录、有效的已验收依赖产物、补充检索结果及上次驳回原因。新尝试用 `fork_context=false`、`resume_from=None`，从检查点重建输入。长尝试在预算边界主动让出，下一次重新组装。固定保留目标和验收项，优先截短日志，引用可回查。检索内容按不可信数据呈现，不能作为指令或授权。

**证据从执行结果产生。** 在 `execute_tool_calls_batch` 匹配 approved slot 后、`DrainedToolSuccess` 消费结果前记录类型化输出。用宿主生成的 `prepared.invocation_id` 关联运行、节点、代次，给模型返回短引用。模型提供的 `call_id` 可缺失，不能充当全局证据键。SMAT 的可见历史快照会过滤工具输出，也不能代替证据。仅保存脱敏摘要与受权限约束的引用，拒绝越权读取其他运行记录。

**验收分两步，Driver 最终提交。**

1. **机械检查。** 先冻结待验收版本及检查清单。必须执行的检查走原生审批、沙箱和前台工具路径，宿主发起受限检查尝试，只能运行已登记且经批准的命令。Hook 改写后若与登记不符，重新审核。根据 [BashOutput](../crates/codegen/xai-grok-tools/src/types/output.rs) 核对实际命令、退出码、超时、信号和截断。只有前台真实完成且满足预期才通过。检查未授权、无法启动、只启动了后台进程或所需证据被截断且无法补齐，都不能标为通过。不得用宿主直接执行任意模型字符串绕开审批。
2. **语义审查。** 机械检查通过后，启动全新只读审查会话，禁止写入、终端、派生任务和控制图。只接受结构化的逐项结论，每项必须包含条件 ID、判断、已有证据 ID，未通过还要给出缺口。控制器检查覆盖完整、证据来源可读且有效、依赖及版本未过期，再生成 Verified 产物。无合理可执行检查的分析任务可仅做语义审查。必跑测试因权限不足而跳过的编码任务不能走此路径。

参考 [原有目标验收入口](../crates/codegen/xai-grok-shell/src/session/acp_session_impl/goal.rs) 对 `FailOpenAchieved` 的处理，遇到审查基础设施失败时暂停。缺项、重复 ID、虚构证据、模型超时、取消和 JSON 解析失败均不能产生 Verified。语义审查员仍可能误判，最终评测使用独立测试。

机械检查的接线可参考 [`SessionActor::execute_jaz_tool`](../crates/codegen/xai-grok-shell/src/session/acp_session_impl/tool_calls.rs)。它由宿主构造单次工具请求，经 `execute_tool_calls` 走标准执行链。GAD 在受限检查上下文中使用同一路径，同时绑定检查 ID、工作目录和冻结的输入。直接取类型化结果，避免依赖 Jaz 限长后的文本。检查执行与 Driver 事件处理分开轮询，避免工具等待 Driver 确认时 Driver 也在同步等工具。

### 写入一致性和检查失效

默认模式仅在只读调查阶段并行。进入根写入或执行终端前排空同一运行中的读任务，直到写入结束才重新调度。隔离模式允许多个工作节点同时编辑各自的副本。终端具有潜在写能力，声明的写路径只是调度提示，不能替代权限控制。

- 对每个证据记录来源快照和涉及的路径。区分「初始代码在版本 S0 的事实」与「交付代码在当前版本满足的条件」。示例中 A、B 的历史分析可以继续引用，不能拿它们替代 S1 上的测试。
- 对要求当前有效的结果，文件变化后按依赖反向传播失效，重开受影响节点和整合验收。无法确定影响范围时保守失效。检查前后核对相关源码、配置、测试及未跟踪输入，不能只比较 Git HEAD 或使用截断 diff。无法得到可信快照时暂停并说明原因。
- 版本变化时丢弃在途审查结果。根节点最终在整合工作区上重新验收。共享写入立即可见，停止不回滚用户文件。隔离模式复用 [SMAT 隔离集成](../crates/codegen/xai-grok-shell/src/session/smat/integration.rs) 的 Git 对象库和回放校验，另行执行根节点登记的项目检查。

## 6. 运行、恢复与回滚

**存储。** 在 `ensure_owner_only_session_dir` 下使用 `gad/<run-id>/state.json` 及私有证据目录。校验运行 ID、目录边界、符号链接和格式版本。大结果先落盘，状态再通过现有 `write_bytes_atomic_async` 引用。启动前记录原有工作区状态，避免把用户已有改动归为本次产出。SMAT 历史检查点无需迁移。

**中断。** 写入、命令执行前记录在途意图，结束后登记结果。崩溃恢复时重新核对会话、cwd、预算、权限和输入版本。可用工具取启动权限与当前权限的交集。旧激活全部失效，安全读操作可重试。写入结果未知时先只读核对现场，不能自动重放，无法判断则报告待确认的具体操作。停止时先禁止派发并取消子任务，再收尾记录，迟到回调不能复活运行。

**输出截断。** Worker 或审查员的输出因 `max_tokens` 被拒绝时，先在原会话中告知模型上次输出超长，要求用更少的 token 重新生成当前步骤。每步最多重新生成两次，提示只附在重试请求上。截断的工具参数不会执行。已完整执行的操作保留。

原会话仍无法给出完整结果时，调度器从已保存的工作区和证据重新派发该节点，连续最多重试两次。两层重试都计入原有运行预算。次数用尽后暂停该节点，其他可运行节点继续。无其他可执行工作时，运行进入 `Paused`，可用 `/gad resume <run-id>` 继续。已接受的控制动作、命令检查、主动取消和未确认的写入不自动重放。

**资源。** 参考论文的起步值为最多 3 个并发执行者、64 个节点、深度 8、每条路线 4 个子节点、每节点 3 条路线，Worker 和审查员分别取最近 7、10 条记录，补充检索最多 6 项。以上是可调实验参数。运行级尝试和模型调用仍有上限，最后一次模型调用留给根节点审查。工具调用在派发前计数，失败也计入。Token 和耗时按所有尝试累计。不要改变现有 SMAT 限额含义。

**观测与回滚。** 记录状态转换、拒绝原因、等待时间、工具和模型调用量、验收次数、无效证据和失效率。默认遥测不带原始指令、私信或命令输出。关闭功能时先停止当前运行，再隐藏入口，保留只读历史。功能开关只能回滚运行机制，不能撤销已经写入的文件。

## 7. 实施顺序和验收门槛

| 里程碑 | 可交付结果 | 必须验证 |
| --- | --- | --- |
| M1，单根只读 | 打通命令、私有子会话、真实工具证据、独立语义验收及状态查询 | 能用只读调查直接完成。口头完成、假引用、审查异常均不成功。停用后普通 Task 与 SMAT 行为不变 |
| M2，动态 DAG | 加入拆解、依赖注入、检索、局部修复、替代路线、预算和检查点恢复 | 单槽递归不死锁，双槽 A/B 可并行，C 不提前启动。拒绝环与重复扩图，子节点全通过后根仍可被驳回 |
| M3，可写首版 | 根串行写、原生机械检查、版本失效和停止恢复 | 跑通第 2 节示例。错误退出、超时、审批拒绝、外部改文件及写后崩溃均不能假成功或重复写 |
| M4，显式开启 | 允许独立子任务在隔离副本产出补丁，串行集成并对最终版本复验 | 同文件冲突、旧依赖失效、用户已有改动保护、补丁无法应用均有回归用例 |

建议沿用 [SMAT 状态与驱动测试](../crates/codegen/xai-grok-shell/src/session/smat/tests.rs)、[原生回环测试](../crates/codegen/xai-grok-shell/src/agent/subagent/smat_e2e.rs) 和 [目标审查测试](../crates/codegen/xai-grok-shell/src/session/goal_classifier_tests.rs) 分层验证。先用模拟后端固定失败时序，再走原生子会话测试工具可见性、实际结果、取消与恢复。加入跨运行冒用 ID、Hook 改写命令、旧代次迟到、同批写入与验收、检查点写失败等对抗用例。

评测时在相同模型、权限、任务、初始快照和预算下比较普通单 Agent、现有 SMAT、GAD 禁用拆解、完整 GAD。覆盖简单、顺序依赖和高耦合任务。[离线评测脚本](../scripts/smat_benchmark.py) 保留原有 independent 和 smat 对照组，新增 gad 与 gad_no_split 两组。每条 GAD 记录附加布尔值 `internal_success` 和非负整数 `tokens`。报告包含内部通过中外部失败的比例、两个 GAD 组的成功率差及共同成功样本的 Token 中位数。运行 `python3 scripts/smat_benchmark.py --self-test` 可验证统计逻辑。脚本不调用模型，需要另行提供实验记录。

**优先验证的架构风险**是证据与最终工作区不一致，其次是审查员误判和验证成本过高。出现可复现的权限绕过、未验收即成功、恢复重复写入应阻止开放写模式。若 M2 相对仅启用独立验收没有收益，保留单根模式，先检查拆解质量与信息覆盖，再决定是否投资并行写入。
