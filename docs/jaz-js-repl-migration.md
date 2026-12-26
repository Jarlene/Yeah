# 在 Yeah 中用 JavaScript REPL 实现 Jaz

**实施状态**　已在 Yeah `2cd4db57` 的工作树上重建核心运行时。上游基线为 [Jaz c603f5cc](https://github.com/jaz-lang/jaz/tree/c603f5cc912458338f003c29929d5fdb5def1b04/src/jaz)。以下先列当前实现，第 1 至 8 节保留迁移前调查、设计取舍和验收目标。当前 API 与差异见 [SDK 说明](../crates/codegen/xai-grok-jaz/README.md)。

## 实施记录

| 阶段 | 已落地的代码与验证边界 |
| --- | --- |
| P0 | 保留原工作区改动，重建 [库入口](../crates/codegen/xai-grok-jaz/src/lib.rs)。清单只保留实际依赖。构建不依赖旧 Rust 求值器 |
| P1 | [单元解析](../crates/codegen/xai-grok-jaz/src/cell.rs)、[统一执行循环](../crates/codegen/xai-grok-jaz/src/runtime.rs)、[严格导出](../crates/codegen/xai-js-repl/src/native.rs) 支持控制台与独立调用。使用 [SDK 测试](../crates/codegen/xai-grok-jaz/tests/sdk.rs) 和 [控制台测试](../crates/codegen/xai-grok-jaz/tests/console.rs) 验证纠错、类型约束、输入预览与外部副作用 |
| P2 | [Shell](../crates/codegen/xai-grok-shell/src/session/acp_session_impl/jaz.rs) 直接把 Host 和取消令牌传给独立调用。原设计中的 LoopModel 和第二层计数已合并进统一循环。回环服务核对控制台 7、子调用 42、主聊天隔离和 5 次采样用量 |
| P3 | [调用桥](../crates/codegen/xai-grok-jaz/src/bridge.rs) 复用宿主工具，用独立 Realm 执行子任务，按输入顺序汇集结果。[只读 RLM](../crates/codegen/xai-grok-jaz/src/rlm.rs) 验证引用范围和来源。[SDK](../crates/codegen/xai-grok-jaz/src/sdk.rs) 提供配置、作用域、校验、事件观察和共享预算 |
| P4 | 本地构建、兼容矩阵、回归和性能抽测。归档能读旧记录。快照测试覆盖撤销变量变化、保留宿主副作用和重置后拒绝恢复。未执行生产部署或线上回滚 |

### 原生 Agent 执行模式

交互式提示和 `/jaz invoke` 由 [SessionActor](../crates/codegen/xai-grok-shell/src/session/acp_session_impl/turn.rs) 调度。两种模式都经过用户输入钩子、回合事件和工具审批。聊天模式处理模型的原生工具调用，Jaz 模式在每轮调用 [Turn::step](../crates/codegen/xai-grok-jaz/src/runtime.rs)，执行一个完整 JS 单元，再把观察结果交给下一轮。手写 JS 直接求值。独立 Rust SDK 继续支持离线驱动。

- [采样](../crates/codegen/xai-grok-shell/src/session/acp_session_impl/sampler_turn.rs) 共用会话 Provider、凭据准备、限流和调用统计。只有聊天模式登记主会话流，Jaz 的预览、历史和变量独立保存。控制台遇到截断会请求完整脚本，独立调用直接报错。
- [上下文](../crates/codegen/xai-grok-shell/src/session/acp_session_impl/jaz/context.rs) 使用当前工作区、项目规则、技能目录和模型窗口。在 Jaz 模式输入 `/技能名 参数` 可加载技能正文。裁剪只作用于发送给模型的记录，保留 JS 变量。子调用和 RLM 不自动获得根任务的技能正文或聊天记录。
- `invoke`、`ainvoke` 和批处理继续使用隔离的 JS Realm，与原生子代理共享采样并发许可。需要原生代理时，在根单元执行 `subagent({prompt: "查找本项目的测试入口"}).text`。只有会话提供 Task 时才可用。[适配器](../crates/codegen/xai-grok-shell/src/session/acp_session_impl/jaz/subagent.rs) 仅接受任务和可选描述，沿用会话权限与模型策略，前台等待结果，取消时终止子任务。子 Realm 不能获得该工具。

[解析入口](../crates/codegen/xai-grok-jaz/src/cell.rs) 在记录执行历史和解析 JS 之前剥离单个完整 Markdown 代码块的外层标记。支持无标签、`js`、`javascript` 和 `js/javascript`，忽略标签大小写。包含额外说明文字、多个代码块、其他语言或不完整围栏时不提取其中的代码。

本次原生调度和代码解析回归共 142 项通过，包括 Jaz 27 项、JS REPL 6 项、共享引擎 13 项、原生 Task 1 项、Shell 86 项和真实终端 9 项。Shell 回归使用与会话一致的 8 MiB 线程栈。终端用本地模拟模型驱动真实的 Yeah 进程和子代理，没有访问线上 Provider。

### 迁移初期的本地测量

P0 至 P4 初次验证共 69 项通过。Jaz 23 项、JS REPL 6 项、共享引擎调用方 xai-grok-code 13 项、Shell 19 项、终端 8 项。Shell 包含需本地回环地址的采样测试。终端首轮并行启动时有两个进程在欢迎页超时，最终构建预热后串行运行全部通过，未改超时和断言。

在 macOS 的 debug 构建上，使用真实 JillClimb 和脚本模型运行。一次抽测中，累计 1、10、100 个简单单元分别耗时 0.139、0.796、5.544 秒，三个时间点的快照操作约 19 毫秒。100 个单元测试进程的最大驻留内存约 16.4 MiB，四个子任务并发测试约 22.3 MiB。数值包含测试进程开销，机器同时进行其他构建，仅作为排查回归的起点。未包含公网模型延迟。

### 有意保留的边界

- 跨 Realm 传 JSON。SDK 仅支持末尾顶层返回、抛出和末尾 await 表达式。完整 Python 对象身份、任意位置的顶层异步控制流和上游全部扩展接口不在本次实现范围。
- 真实工具由 Yeah 原生审批。宿主记录单元内工具请求和结果状态，出错后提醒检查已发生的外部操作。外部系统不提供幂等保证时，模型重新发出的请求仍可能导致重复写入。
- 进程内 Realm 只提供语言级隔离。未开放任意本机文件、Node 模块和直接网络调用。对外部不可信多租户开放前仍须评估进程级隔离。

## 1. 决策与迁移前阻塞

采用现有 Rust 工作区里的分层实现。**Yeah Shell 管模型和权限，Jaz 管一次任务如何反复求解，JillClimb 管 JavaScript 执行状态。** 保留持续控制台 `/jaz` 和独立调用 `/jaz invoke` 两个入口。优先跑通一条有真实 JS 执行、可纠错、有返回值的调用，再接子调用和受控工具。运行时不引入 Python、Node.js、第二套模型客户端或新服务。

| 当前证据 | 直接影响 |
| --- | --- |
| [工作区清单](../Cargo.toml) 已列入两个 crate。[Jaz 清单](../crates/codegen/xai-grok-jaz/Cargo.toml) 依赖 `xai-js-repl`，但检查时 Jaz 目录仅有清单、README 和模板 | `cargo metadata --locked --offline --no-deps --format-version 1` 报 `no targets specified in the manifest`。连工作区其他包的测试都受影响 |
| `git status` 显示旧版 Jaz 的 `src/lib.rs`、`worker.rs`、`rust_toolchain.rs` 等为删除状态。当前 Git 工作树只有一个，未找到 stash | HEAD 中的 Rust 求值器只能参考旧契约。整目录还原会覆盖进行中的 JS 迁移 |
| [SDK 说明](../crates/codegen/xai-grok-jaz/README.md) 描述了 158 个名称、测试、文件权限等，但对应实现和测试目录缺失 | 把这些条目列为待验证清单。既往测试记录不能证明当前版本可构建 |
| [JS REPL](../crates/codegen/xai-js-repl/src/lib.rs)、[Shell 入口](../crates/codegen/xai-grok-shell/src/session/acp_session_impl/jaz.rs)、[调用适配](../crates/codegen/xai-grok-shell/src/session/acp_session_impl/jaz/invoke.rs) 和 [PTY 用例](../crates/codegen/xai-grok-pager-pty-harness/tests/pty_e2e/jaz_mode.rs) 有实际源码 | 这些是优先复用的边界。先用适配层和测试反推缺失的最小 API，再判断需要重建多少 |

**实施时的第一个分支决策**　先保全当前改动，包括未跟踪的 REPL、JillClimb、模板和 Shell 文件。核对本地历史、其他分支和备份里的 JS 版 SDK。找到可验证源码就先恢复到独立工作区并做差异测试，仅补缺口。找不到就按第 8 节重建。不要用空 `lib.rs`、删除 workspace member 或跳过断言来宣告恢复。

## 2. Jaz 真正需要迁移的机制

把 `invoke` 看作一个由模型逐轮编写函数体的函数。模型收到的是对象的可读描述，生成的是可执行代码。运行时持有原数据、执行代码、把观察结果交给模型，直到拿到通过校验的返回值。代码还能再次调用 `invoke`，决定把哪部分数据和历史交给子任务。上游把这种让模型自己编排工作流的能力称为 [Harness as a Language](https://jaz-lang.ai/blog/harness-as-a-language/)。

| 机制 | 上游依据 | Yeah 中的落点 |
| --- | --- | --- |
| 输入有展示和执行两种形式 | [会话初始化](https://github.com/jaz-lang/jaz/blob/c603f5cc/src/jaz/_agent.py#L857-L919) | 同一份命名输入分别生成有长度上限的提示和完整 JS 绑定。任务 `task` 也能在代码中读取 |
| 每轮回复是一段代码 | [CodeOnlyProtocol](https://github.com/jaz-lang/jaz/blob/c603f5cc/src/jaz/protocol/_code_only.py#L264-L372) | 只接受完整 JS。保留原文，语法错误反馈给模型。流式前缀、截断响应均不得执行 |
| 执行结果决定下一步 | [Agent 循环](https://github.com/jaz-lang/jaz/blob/c603f5cc/src/jaz/_agent.py#L1160-L1213) | 一个 Rust 循环处理 Continue、Return、Raise。宿主取消、超时、预算耗尽走独立失败路径 |
| 历史也是代码能处理的数据 | [REPL 历史](https://github.com/jaz-lang/jaz/blob/c603f5cc/src/jaz/repl/_python_repl.py#L1658-L1700) | 在 JS 暴露只读 `__history__`，含先前代码、输出、可恢复错误。允许筛选后显式传给子调用 |
| 递归、作用域和工具 | [子调用](https://github.com/jaz-lang/jaz/blob/c603f5cc/src/jaz/_subinvoke.py#L161-L239) · [scope](https://github.com/jaz-lang/jaz/blob/c603f5cc/src/jaz/_scope.py#L92-L117) | 子调用新建 Realm。普通输入按需传递，显式 scope 可继承。工具以描述和宿主授权绑定，禁止传递实际凭证 |
| 返回值与资源限制可组合 | [返回校验](https://github.com/jaz-lang/jaz/blob/c603f5cc/src/jaz/hooks/_builtin/return_hooks.py#L621-L672) · [预算池](https://github.com/jaz-lang/jaz/blob/c603f5cc/src/jaz/hooks/_builtin/budget_pool.py#L419-L442) | 在提交结果前校验类型和业务规则。按调用树共享预算，每个调用独立计轮次 |

### 用一次真实的上游实验确定兼容范围

在匹配该提交的 Python 源码上用官方 [MockLLM](https://github.com/jaz-lang/jaz/blob/c603f5cc/src/jaz/llm/_mock.py) 固定模型回复。模型选择由脚本指定，协议、执行器、校验和子调用走真实实现。下表给出迁移时采用的对照基准。

| 上游实测 | JS 目标与可见差异 |
| --- | --- |
| 三笔订单中两笔已付款，金额 30 和 12。第一轮取样，第二轮保存筛选结果后误读 `price`，第三轮返回字符串 `"42"` 被类型钩子拒绝，第四轮返回整数 42 | 同样能纠错并返回数字 42。JS 第二轮抛异常时会回滚该单元，所以把筛选放在成功单元，或在重试时重新筛选 |
| 将单项输入的展示限制设为 120 字符，执行器仍读到 20,000 项。上游返回列表与调用方列表是同一对象 | JS 在同一 Realm 内保留完整数据。跨 Realm 只比较 JSON 值，超限显式报错。用 `return rows.length` 验证没有把提示预览当作输入 |
| 父调用把 `task`、上一轮输出和订单传给子调用，子调用可返回原来的第一条记录 | 子调用只看得到授权范围和显式参数。返回记录的副本，修改副本不会改变父 Realm 的对象 |

## 3. 系统边界与数据所有权

```mermaid
flowchart TD
  UI["Yeah TUI / ACP"] --> S["Shell · run_jaz"]
  S --> C["持续 Session · /jaz"]
  S --> I["独立 Invocation · /jaz invoke"]
  C --> A["Jaz · 单一执行循环"]
  I --> A
  A --> P["协议 · 输入、代码、观察、校验"]
  A --> R["xai-js-repl · 每个 Realm 串行执行"]
  R --> J["JillClimb"]
  R --> B["Callback · 宿主校验与调度"]
  B -->|子任务| A
  B -->|工具请求| T["Shell · 审批及 execute_tool_calls"]
  A -->|模型请求| M["Shell · complete_jaz / sampler"]
  A -->|事件| O["Trace · steps / archive / usage"]
```

图中箭头表示运行时调用。编译依赖保持 `xai-grok-shell → xai-grok-jaz → xai-js-repl → JillClimb`。模型和工具通过现有 Host、BaseLLM、Callback 反向注入。上层持有用户会话和权限，下层不依赖 Shell。

| 模块 | 唯一负责的数据与职责 | 不应承担 |
| --- | --- | --- |
| Shell 的 `jaz.rs`、`jaz/invoke.rs`、`tool_calls.rs` | 当前模型、登录态、真实工具清单、审批、取消来源、请求用量、用户输出 | JS 语法改写和第二份执行循环 |
| Jaz 的 Session / Invocation | 会话生命周期、任务输入、声明的返回类型、父子 ID、局部历史、运行限制 | 直接访问令牌、绕过采样器请求网络 |
| Jaz 的协议和 Hook | 提示模板、观察裁剪、结果校验、事件和可控变更 | 扩大宿主权限、篡改已结算用量 |
| JS REPL | Realm、变量、解释器线程、快照、编译、取消和执行结果 | 业务模型选择、文件路径授权、跨用户存储 |
| Shell 的 [Trace](../crates/codegen/xai-grok-shell/src/session/acp_session_impl/jaz/trace.rs) 与 [Archive](../crates/codegen/xai-grok-shell/src/session/acp_session_impl/jaz/archive.rs) | 可审计的步骤和脱敏后的会话记录 | 作为可执行代码重放，或从日志恢复工具授权 |

另一个使用同一引擎的 [xai-grok-code](../crates/codegen/xai-grok-code/src/lib.rs) 有独立的宿主通信协议。可参考它的 Callback 和状态管理。首期直接调用 Rust 库，避免再启动一个进程、转发标准输入输出或把该程序的通用宿主能力带进 Jaz。

## 4. 两个入口，共用一个循环

| 行为 | 持续控制台 | 独立 SDK 调用 |
| --- | --- | --- |
| 入口 | `/jaz`、`/jaz <task>`、`/jaz code` | `/jaz invoke <文本或 JSON 对象>` |
| 生命周期 | 每个会话一个 Realm，手工代码与模型共享。手工单元只执行一次，无隐式模型请求 | 根调用新建 Realm，结束即释放。子调用各自新建 |
| 结束与调用 | `finish(value)`、`invoke(task, inputs, tools)`、`invoke_parallel(...)` | 顶层 `return value`、`return await ainvoke({...})`，逐步支持 `gather` |
| 成功结果 | 更新 `jaz_last` 和合法的捕获名，`?_` 查看上次完成值 | 只返回给调用方并记录步骤，不改控制台变量、主聊天或 `jaz_last` |
| 模型输出截断 | 追加诊断并在剩余预算内重试 | 结束并报错，不能产生代码执行事件 |

保留 [命令分流](../crates/codegen/xai-grok-shell/src/session/acp_session_impl/jaz.rs#L346-L410) 的语义。`clear` 清对话并清除对应的模型可读历史，保留 JS 变量。`reset` 销毁 Realm、历史、捕获和检查点。`exit` 只退出模式。`load` 只读入已保存数据，绑定为 `prev` 等名称，禁止执行存档中的代码。

### 单轮状态机

1. Shell 解析参数，拒绝非法 JSON 对象、冲突名称和保留名。建立根取消令牌、绝对截止时间与共享预算。将输入作为数据绑定，禁止将任务文本直接拼成 JS。
2. 根据入口选择[控制台模板](../crates/codegen/xai-grok-jaz/templates/javascript_repl_description.jinja2)或 [SDK 模板](../crates/codegen/xai-grok-jaz/templates/javascript_sdk.jinja2)。仅描述已实现且本次获准的能力。给模型的输入可裁剪，给解释器的输入超限则在执行前明确拒绝。
3. 检查取消、轮次和调用预算，预占一次模型调用。通过 [complete_jaz](../crates/codegen/xai-grok-shell/src/session/acp_session_impl/jaz.rs#L714-L796) 发旁路请求。采样器负责服务端重试，Jaz 不额外重试。收到完整响应才分配执行单元。
4. 解析代码，执行前应用允许的 Hook 操作。调用 `Repl::evaluate_cancellable`，处理日志、工具和子调用。一个单元只执行一次，绝不在运行失败后改写源代码再跑一遍。
5. 先归类执行结果，再做返回校验。通过后才向外发出完成事件。每轮记录最终结果，保证模型看到的错误与 `/jaz steps` 一致。

| 情况 | 动作 |
| --- | --- |
| Continue | 将有限长的输出、表达式预览或错误作为观察追加。更新 `__history__` 后继续 |
| Return | 验证完整 JSON 和声明类型。类型不符转为 Continue，超过允许失败次数则结束。成功才更新捕获 |
| Raise | 显式终止错误交给调用方。普通语法错误、运行时错误、工具可恢复错误仍进入 Continue |
| 取消、期限耗尽、预算耗尽、解释器失效 | 宿主强制结束并释放子树。禁止模型通过捕获 JS 异常继续请求资源 |

### 目标示例，作为首条离线验收用例

```text
/jaz invoke {"task":"计算已付款总额，返回数字","orders":[{"paid":true,"amount":30},{"paid":false,"amount":80},{"paid":true,"amount":12}]}
```

让脚本模型依次返回以下独立单元。测试宿主额外指定整数返回约束。自然语言里的“返回数字”本身不构成类型校验。

| 轮次 | 模型输出的 JS | 预期 |
| --- | --- | --- |
| 1 | `let paid = orders.filter(x => x.paid); console.log(paid.length)` | 观察到 2，保存 paid |
| 2 | `let tmp = 1; missingFunction()` | 可恢复错误，tmp 回滚，paid 仍可访问 |
| 3 | `return String(paid.reduce((s, x) => s + x.amount, 0))` | 返回类型错误，继续 |
| 4 | `return paid.reduce((s, x) => s + x.amount, 0)` | 数字 42，四次模型请求，零次外部工具调用 |

在控制台做同一测试时，最后一个单元改为 `finish(paid.reduce((s, x) => s + x.amount, 0))`。金额求和可一次完成，四轮只为验证状态机和异常路径。

## 5. JS REPL 中最容易出错的五个地方

### 5.1 顶层 return 与跨轮变量

[native.rs](../crates/codegen/xai-js-repl/src/native.rs#L219-L317) 按脚本编译以保留顶层声明，仅在独立 await 表达式编译失败时尝试异步包装。把每轮代码整体包进函数会让 `let`、`const` 和函数声明随调用结束而消失。

建议按以下顺序实现。

1. 普通脚本完全沿用现有执行器。控制台的 `finish(value)` 往当前单元的结果槽写入候选结果。仅接受一次，要求位于最后，拒绝结束后继续调用工具。
2. SDK 首版支持脚本末尾的一条顶层 `return expr`。用 [syntax.rs](../crates/codegen/xai-js-repl/src/syntax.rs) 的节点和 UTF-8 范围定位。若脚本语法拒绝顶层 return，先在仅供解析的异步函数体中定位并校验范围，扣除包装前缀后再处理原脚本。验证包装没有被输入提前闭合。不能用正则替换字符串、注释或内层函数里的 return。
3. 让末尾表达式写入同一结果槽。首期把 `return await ainvoke(...)` 作为明确支持的终句，可仅对末尾表达式做异步包装，保留前面的声明。分支内提前返回、复杂顶层 await、跨 finally 返回在语义测试通过前明确拒绝并提示拆成多个单元。
4. 顶层显式 `throw` 与函数内部异常要区分。用语法位置和未捕获的终止标记识别，禁止按错误字符串猜测。捕获后已处理的异常不应结束任务。

结果槽须绑定当前 Realm、调用和单元，在执行完成、异步作业排空、取消检查和类型校验结束前不发布。执行失败、重复结束、超时都丢弃候选结果。SDK 默认把同轮打印并返回视为可纠正的协议错误。控制台按现有模板和 PTY 契约单独测试。

### 5.2 预览和返回值分离

`Evaluation.value` 是 [有限预览](../crates/codegen/xai-js-repl/src/native.rs#L334-L405)，深层值可能变成 null，长数组可能变成占位文本。[export_data](../crates/codegen/xai-js-repl/src/native.rs#L424-L500) 会略过不兼容的绑定。两者均不宜直接作为 SDK 返回通道。

- 在 REPL 层复用现有 `json_data` 的无副作用遍历，补充“严格导出一个指定值”的能力。只读取自有数据属性，导出失败必须能区分“不支持”和 JSON null。禁止调用对象的 getter、代理陷阱或 `toJSON` 来取得返回值。
- 跨界允许 null、布尔值、有限数字、字符串、稠密数组、普通 JSON 对象。拒绝 undefined、非有限数、函数、循环引用和不安全整数。大整数用十进制字符串传输。输入先检查精度，再绑定到 Realm。
- 控制台按现有 README 的 32 KiB 返回限制做边界测试。SDK 建议先采用相同上限，按最终 UTF-8 JSON 字节数计。输入、工具回复、观察文本分别设限，不能把展示裁剪误用在业务数据上。超过上限时报告实际限制并建议先聚合或分块。
- 同一 Realm 内允许 JS 函数和对象留在变量里。跨 Realm 按值复制。只有拿到真实需求后才考虑宿主对象句柄、过期与回收机制。

### 5.3 回滚、历史与外部写入

当前执行器在单元执行前做快照。JS 异常或取消会回滚该单元的 Realm 变更。上游 Python 会保留报错前的赋值。建议保留 Yeah 现有语义，明确写入模型提示，避免改变其他 JS REPL 调用方。

| 状态 | 失败后的处理 |
| --- | --- |
| JS 变量、函数、表达式结果 `_` | 编译失败不执行。运行失败回到单元前。恢复失败就丢弃损坏 Realm |
| 执行成功但返回类型错误 | 保留本轮成功的 JS 计算，拒绝发布结果，追加验证错误，允许下一轮修正 |
| 代码、观察、失败原因 | 由宿主在回滚完成后追加，下一轮以只读数据暴露。JS 无法修改宿主审计记录 |
| 模型用量、工具用量、截止时间 | 存在宿主，恢复快照不退款，不延长截止时间 |
| 文件写入、命令、外部请求 | 已发生的副作用无法由 Realm 撤销。反馈中列出执行状态及工具调用 ID，禁止自动重跑整个单元 |

同一工具请求用宿主生成的调用 ID 关联审批、执行和回复。重复投递同一 ID 只能读取已知结果。写入后失联标为结果未知，先查询状态，再由现有权限流程决定是否重新发起。模型重新生成的相似请求有新 ID，不能承诺外部操作恰好一次。

### 5.4 子调用与并发

一个 Realm 对应一个串行解释器线程。[宿主桥](../crates/codegen/xai-js-repl/src/native.rs#L58-L104) 在 JS 线程等待 Rust 回复。因此 `Promise.all` 包装多个阻塞的 `__dispatch` 并不能让工具并发执行。

- 第一阶段支持单个子任务。父 Realm 暂停，Rust 在新 Realm 中运行子任务，返回严格 JSON。父任务不得持有子任务需要的会话锁、采样许可或审批锁。子任务不能重新进入父 REPL。
- 沿用控制台 `invoke_parallel`，一次提交整个批次。SDK 的 `gather(ainvoke(...), ...)` 要先让调用构造延迟请求，再由 gather 一次提交。单独 await 时再提交单个请求。在此之前模板只承诺串行调用。
- Rust 侧限制并发，初始沿用 `MAX_PARALLEL_INVOKES`。结果按输入序号归位。一个分支终止失败时取消尚未完成的兄弟，仍记录已发生的工具操作。并发许可只包住正在进行的工作，避免所有父任务占满许可后等待子任务。另限存活 Realm 总数，容量满时明确拒绝，不能无限排队。
- 例子：父任务用 JS 对十万条记录做确定性过滤，仅将少量疑似异常记录和 `task` 交给子任务分类，随后按 ID 合并。若只需算总额，直接用 reduce，零次递归。大数据通过宿主受控分块读取，不能一次越过输入限制。

下面是目标协议的两个父任务单元。假设宿主传入 `task` 和 `orders`，每行还含客户信息。先挑出需要理解备注的行，只把允许的字段交给子任务。示例中的备注也应由宿主按数据策略检查。

```js
// 第一轮，保留待分类数据，模型只看到数量
let pending = orders.filter(x => x.needsReview)
    .map(x => ({id: x.id, note: x.note}))
console.log(pending.length)
```

```js
// 第二轮，交给独立子任务。父任务直接转交子任务的结果
return await ainvoke({
    task: "根据备注筛出疑似重复扣款的订单，只返回订单 ID 数组",
    rows: pending,
    countCheck: __history__[0].repl_output
})
```

子任务拿到 rows 与 countCheck，无法从自己的命名空间读取父任务的 orders。若任务无需工具，宿主应给该子任务空工具清单。只靠提示词中的“只返回 ID”无法保证正确性，父调用的返回校验还应拒绝非数组、重复 ID 和不属于 pending 的 ID。为校验动态范围，可把子结果保存在父 Realm，再用确定性代码检查，或由宿主用权威输入复算允许集合。

### 5.5 工具授权、预算和取消

工具列表来自 [Shell 的允许类别](../crates/codegen/xai-grok-shell/src/session/acp_session_impl/jaz.rs#L921-L935)。每次请求都走 `GrokJazHost.call_tool → execute_tool_calls`，复用[原生审批与结果捕获](../crates/codegen/xai-grok-shell/src/session/acp_session_impl/tool_calls.rs#L334-L391)。现有工具返回 `{text, notes}`，文本上限 8 KiB，不能默认把截断的工具结果当成完整文件。

1. 宿主逐次校验请求类型、参数、调用归属、大小、权限与剩余预算。即使直接调用 `__dispatch` 也要经过同样检查。子授权取父授权与子请求的交集。空列表表示无工具。工具描述和返回文本都按不可信数据处理。
2. 默认不开放文件、进程、网络、Node 全局对象或任意模块加载。首批只通过现有工具桥提供能力。README 中的 `open`、`require` 和属性规则单列评审。静态属性过滤无法覆盖动态访问。进程内 Realm 无法提供操作系统级隔离。
3. 调用树共享模型次数、工具次数、截止时间和取消令牌。每个子任务单独计轮次，根深度在 SDK 中从 1 开始，界面从 0 开始。继承式限制随子树传播，局部 ReturnType 只校验本次。局部预算只能进一步收紧。
4. [共享调用树](../crates/codegen/xai-grok-jaz/src/runtime.rs#L76-L146) 统一预占调用次数后再派发，采样器记录实际用量。可选的 BudgetPool 对多个任务施加额外总额限制。
5. `run_jaz` 把根令牌传给持续会话和[独立调用](../crates/codegen/xai-grok-shell/src/session/acp_session_impl/jaz/invoke.rs)。模型、排队审批、所有子调用及 [evaluate_cancellable](../crates/codegen/xai-js-repl/src/lib.rs) 受根调用取消控制。控制台在执行中被中断后废弃 Realm，下一次使用新实例。

## 6. 事件、记忆与 RLM 的边界

[事件](../crates/codegen/xai-grok-jaz/src/lib.rs#L50-L90) 包括调用开始和退出、模型开始和截断、单元发送和退出、工具调用及结果。宿主强制权限检查，Hook 只能在许可范围内改变行为。第一批实现 IterationLimit、RecursionLimit、返回校验、观察记录。完整 Effect 合并规则留待后续。

每条记录关联根调用、父调用、当前调用、单元、模型请求和工具请求的 ID。记录深度、结束原因、延迟、用量和是否发生写入。默认省略凭证与敏感原文，`/jaz save off` 禁止新的持久化轨迹。主聊天只接收面向用户的结果，内部 JS 消息留在 Jaz 历史。快照只用于当前进程，归档保留可读数据和版本号。

RLM 是受限的子任务。保留 [PTY 用例](../crates/codegen/xai-grok-pager-pty-harness/tests/pty_e2e/jaz_mode.rs#L102-L121) 所需的 `rlm(...)`，独立 Realm 只允许对授权文本进行分块检索和读取，不能继承常规工具或控制台变量。按根 README 的约定测试 UTF-8 分块、绝对分块 ID、父子范围交集和引用证据。首期无需另建长期记忆数据库。

## 7. 技术取舍与风险审查

| 决策 | 收益 | 成本和处理 |
| --- | --- | --- |
| 两个入口共享执行循环 | 预算、错误与审计逻辑只写一次 | 两套终止语法需要单独的解析、模板和回归测试 |
| 使用内嵌 JillClimb | 沿用已有线程、快照与回调，无额外运行环境 | 解释器缺陷会影响宿主。若产品要求运行不可信多租户代码，隔离进程和 OS 资源限制应成为上线前置条件 |
| 限定跨界数据为严格 JSON | 调用、归档和权限边界易验证 | 无法跨 Realm 传对象身份、闭包、异常实例和任意大整数。接口文档必须公开差异 |
| 每个单元做快照 | 错误恢复简单，可重现 | 大会话和深递归可能拖慢执行。首轮测 1、10、100 单元与 1、4 并发下的峰值内存、快照耗时和取消延迟 |
| 复用 Shell sampler 与审批 | 登录、重试、成本和权限保持一致 | 宿主关闭或审批延迟会阻塞请求。持续轮询模型与工具队列，取消时关闭未开始的请求 |

需要主动验证的故障包括并发争抢最后一次调用、子树深度耗尽、模型截断但前半段语法合法、审批中取消、已写入后断连、恢复损坏快照、旧归档载入、历史增长超出上下文。对超长历史优先裁剪模型可见观察并保留明确的省略标记，不能静默改变 JS 原始输入。

## 8. 实施顺序和退出条件

### 代码改动边界

以下为建议组织方式。恢复出已有实现时优先沿用原路径。相对路径以 `crates/codegen/` 为根。

| 位置 | 第一批改动 | 保持稳定的接口 |
| --- | --- | --- |
| `xai-grok-jaz/src/lib.rs` 及内部模块 | 补齐 Session、Invocation、模型适配、事件、限制和单轮循环。首先实现 Shell 已引用的方法 | `Session::eval`、`prompt_capture`、`ainvoke`、`Host`、`BaseLLM` |
| `xai-grok-jaz/templates/` 及协议模块 | 分入口渲染，绑定输入和历史，转换结束语句，验证返回类型 | 持续模式用 finish，独立调用用 return |
| `xai-js-repl/src/{lib,native,syntax}.rs` | 按需要补单值导出和语法范围检查。回归验证另一个使用者 xai-grok-code | 保留 Evaluation 的预览语义、Callback 以及现有快照行为 |
| `xai-grok-shell/src/session/acp_session_impl/jaz.rs` 与 `jaz/invoke.rs` | 贯通取消令牌，核对计数和事件顺序，复用现有审批及旁路采样 | 主聊天、模型选择、用户审批、会话用量 |
| Shell 的 `jaz/{trace,archive}.rs` 及 Pager PTY 用例 | 仅按事件新增字段补兼容读取与回归测试 | 旧存档可读、命令格式不变、日志不触发执行 |

### 里程碑

| 阶段 | 实施范围 | 通过后才能进入下一阶段 |
| --- | --- | --- |
| P0 恢复可构建基线 | 核实源码来源。找不到 JS 版时，从 Shell 引用反推真实类型和最小库目标。记录 Shell 尚未满足的接口，保留旧代码和用户改动的独立备份 | metadata 成功，`xai-js-repl` 单测独立通过。建立现状清单，区分丢失、未实现、已验证 |
| P1 离线执行 | 在 `xai-grok-jaz` 重建或补齐输入绑定、协议、Session、Invocation、单轮循环和 Mock 模型。仅在 `xai-js-repl` 补必要的严格单值导出 | 第 4 节四轮示例通过。证明手工单元不调用模型，变量跨轮保留，失败回滚和类型错误可恢复 |
| P2 接回 Yeah | 满足 `jaz.rs`、`jaz/invoke.rs`、trace、archive 所需接口。接当前模型、单个子调用、原生工具审批和根取消。提供两个入口的最小完整路径 | Shell 编译和下方回环测试通过。生成结果 7 与 42 互不污染，截断代码零执行，主聊天不变，用量可核对 |
| P3 递归及并发 | 补足作用域、共享预算、调用树、批量子调用、受限 RLM 与归档兼容 | 并发不超额，子权限不扩大，审批不中断模型队列，取消无孤儿任务，PTY 的 Jaz 组全部通过 |
| P4 发布与扩展 | 补齐已承诺且有使用方的 SDK 接口，逐项标记上游兼容、差异和暂不支持项。校对模板、帮助、README | 基于同一批脚本回放生成兼容矩阵，离线和集成测试均通过，完成回滚演练。独立供应商适配和高级跟踪另行排期 |

P0 后可并行准备 JS 执行边界与 Shell 契约测试。P1 先用离线脚本确定语义，P2 再引入真实宿主调度。仅恢复公开名称不能作为行为验收依据。

### 回归清单

| 测试层 | 必测内容 |
| --- | --- |
| REPL | 多轮 let、const 重声明、函数内部 return、字符串和注释、中文偏移、独立 await、未处理 Promise、失败回滚、预算持续消耗 |
| 数据 | 20,000 项输入仅展示少量，计算完整长度。超过 256 项但在字节限制内的返回数组必须完整。超限、getter、循环引用、危险整数、null 与 undefined 分别验证 |
| 任务 | 四轮纠错、同轮打印与返回、无结果的空回复、显式 throw、类型校验失败上限、局部 Hook 不污染子任务 |
| 权限 | 直接 dispatch、未授权工具、子任务越权、审批拒绝、重复请求 ID、已执行后超时、关停后的迟到回复 |
| 端到端 | 控制台和独立调用隔离、两种模型接口的截断、主聊天历史与 token 估计不变、真实 session 用量计入、取消后可重新使用、旧归档可读 |

### 可复现的验证命令

工作区清单已恢复。下列命令用于复验。PTY 测试需要仓库要求的二进制和终端环境，回环服务需要本地端口绑定权限。严格检查聚焦本次重建的两个包，Shell 单独检查以便区分现有警告。

```sh
cargo metadata --locked --offline --no-deps --format-version 1 >/dev/null
cargo test --locked -p xai-js-repl
cargo test --locked -p xai-grok-code
cargo test --locked -p xai-grok-jaz
cargo check --locked -p xai-grok-shell
cargo test --locked -p xai-grok-shell --lib jaz
cargo test --locked -p xai-grok-shell --lib jaz_agent_loop -- --ignored
cargo test --locked -p xai-grok-pager-pty-harness --test pty_e2e_shell_tools jaz_mode:: -- --ignored --test-threads=1
cargo fmt --all -- --check
cargo clippy --locked --no-deps -p xai-js-repl -p xai-grok-jaz --all-targets -- -D warnings
cargo clippy --locked --no-deps -p xai-grok-shell --lib --tests
```

### 发布与回滚

先用脚本模型和回环服务验证，再对受控会话启用独立调用，最后切换持续控制台。沿用现有命令可用性判断，必要时单独关闭新入口。新旧执行器不得对同一写入请求做双跑。发布前保留已验证的可运行二进制和存档样例。回滚时先停止新调用，取消并回收子树，切回已验证版本。仅恢复数据，不自动恢复运行中 Realm、在途写操作或新版本工具授权。

**第一批交付的判断标准**　用户在原来的 Yeah 会话里先让控制台返回 7，再通过独立 JS 调用和一个子任务返回 42，随后仍能读到控制台的 7。过程可以查看步骤、取消和审计，主聊天没有被内部代码污染，计费记录只统计实际发生的请求。
