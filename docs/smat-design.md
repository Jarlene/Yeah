# 在 Yeah 中实现 SMAT 自管理智能体团队

**实验功能 · 默认关闭**　设计基线为 94ff2f4f。论文依据为 Zhang 等人的 [Self-Managing Agent Teams Achieve Collective Intelligence，v1](https://arxiv.org/abs/2612.34628)。本节说明当前实现，后续章节保留设计目标与评测方法。

## 使用方法

在用户配置 `~/.grok/config.toml` 中显式启用并重启使用本源码构建的客户端。若已存在同名表，直接修改表内字段。需要根会话允许 Task 且启用 general-purpose 子代理。

```toml
[subagents.smat]
enabled = true
max_active = 4
max_members = 12
max_attempts = 36
```

每个根会话一次启动一个团队。普通启动时，成员直接在根工作区操作，文件修改立即可见。使用 `--read-only` 禁止编辑、写入和终端，或在 Git 仓库根目录使用 `--isolated` 生成候选补丁。

```text
/smat start 编写参数校验和单元测试，运行 node tests/run.mjs 验证
/smat start --read-only 梳理会话恢复路径，独立核对取消逻辑，列出证据
/smat start --isolated 给参数解析增加边界校验并补回归测试
/smat status
/smat status <运行 ID>
/smat topology
/smat topology <运行 ID>
/smat board
/smat stop
/smat stop <运行 ID>
/smat reconcile <运行 ID>
/smat resume <运行 ID>
/smat verify <运行 ID>
/smat verify <运行 ID> -- node --test
/smat apply <运行 ID>
```

- 启动后可以继续聊天。状态和共享板通过 ACP 命令输出在终端查看，结束时返回成员报告。停止是终态。恢复命令适用于同一会话、同一工作区和相同限额下的非终态检查点，不重放无法确认是否完成的在途操作。
- 默认继承根会话已启用且子代理也获准使用的本地文件和前台终端工具，包括 `write`、`search_replace` 和 `run_terminal_command`。已有权限规则、审批和沙箱继续生效。计划模式下启动只读团队。普通 Task、调度器和后台命令不开放。共享目录中的修改由成员协调，停止运行不会撤销已有改动。
- 运行保存启动时的工具范围，恢复时与当前根会话权限取交集。升级前启动的只读运行仍为只读，想使用新权限需重新启动团队。
- 成员通过 `team_member` 和 `team_board` 协作。SMAT 不限制 `team_member` 的交接说明、等待和唤醒原因、退场摘要或剩余工作说明的字节数，也不限制这些操作的参数总字节数。成员自然结束时完整保存摘要。必填文本仍须非空，`refs` 仍单独校验。
- 招募时可选择继承招募者最近的可见消息。继承的历史消息最多 16 KiB，排除系统指令、推理和工具结果。`handoff` 单独传递，不占用这部分额度。成员自己被唤醒时使用原生成员会话恢复。
- 隔离模式在会话私有目录创建成员副本，基于受跟踪的常规文件及其本地修改，排除符号链接、未跟踪文件和部分敏感路径。完成时串行三方集成，导出 `candidate.patch`，冲突时保留单独补丁。报告提供路径。用户工作树保持原样。宿主会校验补丁能在初始快照上重放，拒绝空补丁。由于未执行项目命令，候选交付标为 `Partial`，应用之前仍须检查内容并在目标环境跑项目测试。
- `Succeeded` 表示团队已提交完整报告或提供了接手证据。项目实测结果、候选补丁与落盘状态单独显示。仅凭成员自述无法确认业务验收。
- SMAT 不限制团队运行总时长和累计 token。旧配置和检查点中的总时长、截止时间和 `total_tokens` 会被忽略，已结束的运行仍保持终态。`/smat status` 仍显示累计用量。并发数、累计人数、尝试次数和模型原有的单次请求限制继续生效。要主动结束运行，请使用 `/smat stop`。
- [运行时](../crates/codegen/xai-grok-shell/src/session/smat.rs)、[状态机](../crates/codegen/xai-grok-shell/src/session/smat/state.rs)、[隔离集成](../crates/codegen/xai-grok-shell/src/session/smat/integration.rs)、[工具协议](../crates/codegen/xai-grok-tools/src/implementations/grok_build/smat.rs) 和 [原生回环测试](../crates/codegen/xai-grok-shell/src/agent/subagent/smat_e2e.rs) 是主要入口。执行 `python3 scripts/smat_benchmark.py --help` 查看离线评估输入格式，执行 `--self-test` 验证统计逻辑。

### 成员自主选择 Skill

启动方式不变。成员首次接到任务时，通过 `team_member` 查询当前可用的技能，结合自己的职责、验收条件和工具权限选择。没有合适的技能就直接工作。接手其他任务、验收目标变化或工具不兼容时重新评估。普通唤醒时沿用上下文中仍适用的说明。具体选择由成员模型决定。

例如，接手接口检查的成员可以依次调用以下操作。技能名以当前目录返回的值为准。

```jsonl
{"op":"list_skills"}
{"op":"load_skill","name":"qa:interface-check"}
```

目录沿用会话的 SkillManager，遵守项目可信范围、启用状态、`disable-model-invocation` 和按路径激活的条件。成员访问文件可以激活继承的条件技能，不能把工作区内新发现的文件注册为宿主可读取的技能。没有文件读取权限时，目录为空。加载技能不会启用额外工具、修改审批规则或自动运行脚本。若 `SKILL.md` 显式链接同目录下 `references/` 内的 Markdown 文档，成员可以在 `load_skill` 中附加返回的数字编号 `reference` 读取该文档。宿主拒绝任意路径、越界链接和通过符号链接跳转的文档。

`/smat status` 和 `team_member(list)` 显示每个成员最近成功加载的最多八个不同技能，最近一次在末尾。历史跨唤醒保留。技能正文和目录只随工具结果交给调用者，团队检查点只记加载元数据。实际采用的技能和验证证据应在成员交付报告中单独说明。

### 故障处理和恢复

普通启动在只有只读工具时会检查常见开发指令的开头，如“开发”“实现”“修复”和 `implement`。命中时在招募前报告缺失权限。只需调研时显式使用 `--read-only`。该检查不能识别所有自然语言目标，启动信息中的实际权限仍需留意。

确认鉴权失败或额度耗尽时，团队进入 `Interrupted`，暂停派工，保留认领、已有文件与成员会话。普通 429 和没有额度信息的 403 不触发这一暂停。处理服务问题后用 `/smat resume <运行 ID>`，恢复时先派出一个成员，收到团队工具调用或该次执行结束后再放开其他执行槽。人数与尝试次数上限继续生效。

使用 `/smat status <运行 ID>` 查看当前会话的历史检查点。若状态停在 running 且可以独占运行锁，显示中断。遇到未经确认的执行，先核对文件和外部进程，再用 `/smat reconcile <运行 ID>` 核查子会话的终态回执。没有匹配回执时保留原检查点并拒绝恢复。核对成功后仍需显式 resume，成员会收到先检查现场的提示。回执只能证明执行已结束，无法证明外部副作用已经完成。带 ID 的 stop 只接受当前团队的完整 ID。

### 隔离交付和验收

1. `/smat verify <运行 ID>` 核对原始工作树、候选内容和临时副本，列出文件变更与可检查的副本目录。工作树保持不变。每次预览使用独立目录。
2. 需要项目测试时，在同一条 verify 命令后加 ` -- <命令>`。只运行用户提供的命令，要求当前会话有终端权限，并复用 macOS sandbox-exec 或 Linux bwrap 的写入隔离。缺少隔离工具时拒绝执行。此机制限制写入范围，不隔离网络和所有读取能力，请仅运行可信项目的检查。命令在新副本中运行，结束后回收该副本，测试写入不会进入补丁。退出码为零且无超时、信号和截断时，记录本次检查通过。此结果只覆盖该条命令。
3. 确认变更后使用 `/smat apply <运行 ID>`。应用需要写权限并会重新核对基线、候选补丁和未跟踪文件冲突。它直接应用原候选，不复制预览目录，不修改 Git 索引。项目测试与应用是两个独立操作，应用本身不会执行测试或把 Partial 改成 Succeeded。
4. 应用前保留逆向补丁 `integration/reverse.patch`。多文件写入无法保证原子性，出错时先检查实际差异。基线改变或补丁被修改时拒绝应用。

### 通信负载和接手证据

`/smat topology` 可在执行中反复查询。按成员显示招募来源、状态、累计 token、未读数量、等待说明、主要收件人、认领和待交接项。抄送按一次发送、多个投递统计。旧检查点中无法分配到成员的用量单列。大团队通信集中时会提示分组汇总。

- 先用 `team_board` 的 `{"op":"search","compact":true}` 查询笔记索引，再按 `note_id` 取正文。关键字仍可检索完整正文。
- 通过 `team_member` 的 `{"op":"send","target":"claim:engine/api","body":"请核对接口变更"}` 直接联系当前负责人。交接后消息会按最新所有权路由。无人持有认领时返回错误。
- 共享端口、数据初始化和迁移可用一致的 `resource/<名称>` 键认领。成员需遵守同一命名约定，认领无法拦截直接运行的外部进程。
- 退场时把可选建议放在 `follow_up`，只在确有剩余工作时填写 `remaining`。若失败任务重新开放，接手人须先接受认领，再以同键发布带非空 `refs` 的 result，最后释放认领并完成。每项都具备接手证据才算覆盖，原失败记录保留。

## 成员之间怎么通讯

同一运行内的任意两个在队成员都能直接联系。A2 可以找 A4，不需要通过 A1 转发。定向消息和共享板在只读、共享工作区和隔离模式中均可用。下面的 JSON 是成员调用工具的参数。用户在根会话通过 `/smat status` 查看消息流向和读取数量。例如 `A2 → A4 · 1/2 read` 表示 A2 给 A4 发了两条，A4 已查收一条。已查收的记录会保留。消息预览只发给收件成员，`/smat board` 只展示公开笔记。

| 需求 | 使用方式 |
|---|---|
| 找同伴 | 调用 `team_member` 的 `list`，查看自己的 ID、同伴的 `member_id`、`state` 和 `can_send` |
| 定向讨论 | 用 `send` 发送，接收方用 `inbox` 查收，再向消息中的 `from` 回复。接口有变更、遇到阻塞或准备交接时，及时联系相关成员 |
| 全队同步 | 用 `team_board` 发布和检索约定、认领、进度、阻塞与结果。发帖不会自动通知所有人，紧急变更可把笔记 ID 和版本发给受影响成员 |
| 等待结果 | 先查自己的 `inbox`，处理消息后用返回的 `signal_seq` 调用 `wait`。有消息到达时自动唤醒，无需额外调用 `wake`。单纯提醒或提示重读共享板也可以用 `wake` |

### 按职责联系同伴

大任务由 A1 统一契约、裁决和最终集成，优先招募 2 到 3 位组长。组长负责组内招募、交接和失败接管，跨组同步后向 A1 发一份汇总。重实现工作可以另交给工程成员。小任务直接协作即可。组长是协作约定，所有成员仍有相同的招募与通信权限。

招募时写清组长、接口消费方和结果键前缀。成员从共享板核对认领记录，从 `team_member list` 确认对方仍在队。接口变更直接通知消费方，影响集成时抄送 A1。只发给 A1 的消息不会自动转发。

### 订阅、汇总与抄送

例如，界面组依赖引擎契约，先用 `team_board` 订阅，再搜索已有记录。订阅按键的字面前缀匹配，建议用斜杠区分命名空间。订阅保存在检查点中，覆盖新增、编辑和删除的带键非认领笔记。认领交接沿用独立的通知流程。

```jsonl
{"op":"watch","prefix":"engine/"}
{"op":"search","kind":"contract"}
```

引擎组在 `team_board` 发布完整结果，建议把以下字段编码为正文中的 JSON。普通文本仍然可用。

```json
{"op":"post","kind":"result","key":"engine/collision","body":"{\"status\":\"done\",\"files\":[\"collision.js\"],\"interface_changes\":[\"新增 hitTest\"],\"tests_run\":[\"collision.test.js\"],\"failures\":[],\"blockers\":[]}"}
```

回执的 `notified` 列出已经通知的成员，不再逐个发信。通知来自 `team_board`，只带笔记类型、编号、版本和编辑人。连续未读通知合并为一份摘要，用 `{"op":"search","note_id":21}` 查正文。等待中的订阅者最迟在首条通知约 2 秒后重新排队，原有超时更早则以原超时为准。阻塞笔记和直接消息会立即唤醒。实际开始执行仍取决于并发槽和启动额度。

同一作者对同一键最近一次结果重复提交相同正文和引用时，返回原编号及 `deduplicated: true`，不再次通知。发送与本人现存结果正文完全一致的消息时，主机只投递对应笔记的编号和版本。每个组长只需汇报最多五行摘要和笔记编号。

以下是三种可选的 `team_member` 发信方式。抄送只接受成员 ID。主机先验证全部目标，再去重投递。主题消息发给订阅了匹配前缀的在队同伴。广播和主题都会排除自己。无人可接收时返回 `no_recipients`。

```jsonl
{"op":"send","target":"A4","cc":["A1"],"body":"碰撞接口有变更，见 #21。"}
{"op":"send","target":"topic:engine/collision","body":"请复核边界用例。"}
{"op":"send","target":"team","body":"集成窗口已开启。"}
```

用 `team_member list` 查看自己的 `watches`，用 `team_board` 的 `{"op":"unwatch","prefix":"engine/"}` 取消订阅。

### 唤醒后同轮查收与检索

成员收到新消息或带着未读消息恢复时，下一次常规模型请求会附上未读预览。预览包含最新 8 条未读消息的编号、发送者和每条最多 384 字节的正文片段。普通消息保留开头，共享板摘要优先保留最新的笔记编号和版本。`omitted` 表示未展示的消息条数，`truncated` 表示该条预览不完整。预览作为不可信数据随请求发送，不追加到会话历史，也不推进已读游标。

例如预览中有 `result #21 v2 by A3`，且 `after_id` 为 12，成员可以在同一轮发出以下两个调用。

| 工具 | 参数 |
|---|---|
| `team_member` | `{"op":"inbox","after_id":12}` |
| `team_board` | `{"op":"search","note_id":21}` |

前者查收所有新消息并返回最新的 `signal_seq`，后者直接取笔记正文。按查询返回的当前版本处理变更。预览不会代替 `wait` 或 `retire` 前的查收。

### 示例 · A2 向 A4 确认接口

以下各行依次为独立的 `team_member` 调用。A2 先查名册、发问，再检查自己的收件箱。

```jsonl
{"op":"list"}
{"op":"send","target":"A4","body":"你负责的 loadConfig() 返回 Promise 吗？"}
{"op":"inbox"}
```

如果尚未收到答复，且 **A2 自己** 的收件箱返回 `signal_seq=0`，A2 可以释放执行槽等待。不要使用 `send` 回执中对方的序号。

```json
{"op":"wait","reason":"等待 A4 确认接口","seen_signal_seq":0,"timeout_s":120}
```

A4 查收后，根据消息里的 `from` 回复。A4 可随时在同一运行中主动发起其他对话。

```jsonl
{"op":"inbox"}
{"op":"send","target":"A2","body":"是，返回 Promise<Config>。接口已写入共享板第 17 条 v2。"}
```

A2 恢复后调用 `{"op":"inbox"}` 查看答复。默认返回发给本人的全部消息。后续可把上次返回的 `read_through` 作为 `after_id` 只取新消息，不能跳过未读项。

### 投递和失败处理

- `list`、`send` 和 `inbox` 可以与其他工具同轮调用。只有 `wait` 和 `retire` 必须单独调用。若把发送和等待放在同一轮，先检查发送回执，只重试等待，避免重复投递。
- 调用时请把必填的 `op` 写在首位。成员漏传时，运行时可根据 `target + body` 补全私信、`handoff` 补全招募、`summary + outcome` 补全退场、共享板的 `kind + body` 补全发帖。招募时误用的 `body` 会并入 `handoff`，两段文字有重复时保留包含完整内容的那段。若同时缺少 `op` 和 `handoff`，只有带 `context` 或 `claim_key` 的 `body` 才能识别为招募。仍有歧义、操作名错误或字段冲突时，工具会返回参数示例。
- 成员执行命令或等待模型返回期间，消息会先入箱，不会中断当前工作。收件人要到下一次模型请求前才有机会响应。`wait` 的 `timeout_s` 只决定该成员何时重新排队，不会结束团队。
- 成员身份由运行时绑定。发送成功表示已写入目标收件箱和检查点，回执包含 `message_id`。要确认对方已处理，请让对方明确回复。消息正文不会自动公开到共享板，运行检查点包含消息正文，请勿写入凭据。
- 正在工作的成员会在下一次安全的模型请求前收到查收提醒。等待中的成员自动排队，正在暂停的成员在当前轮结束后排队。多条提醒可以合并，收件箱保留每条消息。重复提交同一调用 ID 和参数不会重复投递。
- 有未读消息时，`wait` 和 `retire` 会返回 `unread_messages`，先调用 `inbox` 处理。若消息与自然结束同时到达，成功结束的成员会重新排队。等待回复时请使用 `wait`，已经退出、失败或取消的成员不能再接收消息。
- 发给自己、未知目标或已退出成员会报错。重新查询 `list` 选择在队成员，必要时把问题发布为共享板上的 `blocker`。团队停止或尝试次数耗尽时无法保证再次启动或收到回复。

## 任务动态再分配

每次启动的首轮及之后每隔 5 个工具轮次，主机检查协调负载。全队累计至少 8 条收件记录且本人占比超过 50%，或本人本次启动已提交至少 10 个工具调用且 `team_member` 与 `team_board` 的协调操作合计占比超过 30%，会提示将汇总、跟进与失败处理交给组长或空闲成员。查询和加载 Skill 计入工具总数，不计入协调操作。提示不会强制变更认领关系。

未完成的认领重新开放时，主机把交接说明发给一位候选人，同时向订阅了该任务键的其他同伴发送包含编号和版本的提醒。候选人不会收到重复通知。

成员因模型输出上限被截断时，若启动额度足够，主机会保留原认领并从原会话续跑一次。每个成员最多重试一次，已排队成员的额度优先。再次截断、额度不足或其他失败时，未完成的认领转为公开交接，优先通知等待中、无未读消息、同组的候选人。空闲成员核对工作区后直接用当前版本执行 `accept`，无需先询问 A1。主机原子更新归属并向仍在队的原负责人发送回执。

成员调用 `team_member` 的 `{"op":"list"}` 可以查看 `capacity`。例如，团队已启动 6 人且没有排队时，返回值中可能包含以下数据。

```json
{
  "capacity": {
    "max_active": 16, "active": 6, "available_slots": 10, "queued": 0,
    "max_members": 128, "remaining_members": 122, "remaining_attempts": 506
  }
}
```

`available_slots` 表示当前空闲执行槽。`remaining_members` 按累计成员数计算，退出不会归还名额。`remaining_attempts` 是剩余启动次数，唤醒也会消耗。招募时先为每个排队成员预留一次启动机会。

每个成员在常规模型请求中都会看到最新容量，旧快照不写入对话历史。部分回复续写时跳过注入。扣除排队需求后，若至少一半执行槽空闲且仍可招募，成员在本次启动的首轮和之后每隔 5 个工具轮次收到拆分提醒。提醒要求先检查认领，再把可并行的独立任务交给同伴。宿主不会自动补齐人数。招募额度不足时，提示成员与现有同伴协调。

A2、A3 和后续成员与 A1 承担相同的拆分和招募责任。每次接到任务，先找出可以并行执行、独立验收的部分。执行中持续留意新任务，每次收到消息、任务变更、遇到阻塞或被唤醒时都重新评估。

招募前查共享板，按工作范围核对已有认领。即使任务键不同，范围重叠时也先联系负责人，避免重复招募。**每个可以独立验收、尚未认领的并行子任务，默认优先招募一位新成员负责。** 直接用 `team_member recruit` 指定稳定的 `claim_key`，让宿主把任务登记给新成员。交接说明要写清范围、依赖、验收办法和结果接收人。

例如，A2 从 A1 接到解析器任务，约定接口后，可以直接调用 `team_member` 招募同伴并行编写边界测试。A2 继续实现解析器，最后合并验证。

```json
{"op":"recruit","claim_key":"parser/edge-tests","handoff":"只负责 tests/parser.rs，按约定的解析器接口覆盖空输入。运行 cargo test parser，把失败用例发给解析器负责人。"}
```

招募成功后，即使新成员仍在排队，任务也已有负责人。招募者可以继续其他工作，或用 `wait` 让出执行槽。细小步骤和紧密耦合的工作由当前成员一起完成，避免原样转派整个任务。招募额度耗尽时再联系空闲同伴或自行处理。

已有负责人的任务先直接联系负责人。遇到阻塞、负载不均或新依赖时，查 `team_member list` 的 `claims` 和 `offers`，再用 `team_board search` 核对任务范围。空闲成员可以主动接手公开任务，无需 A1 审批。

### A2 把已有任务交给 A4

以下是成员发给 `team_board` 的参数。假设第 7 条认领属于 A2，当前版本为 3。A2 先停止修改这个范围，写明已完成的工作、剩余步骤和验证方法。

```json
{"op":"offer","note_id":7,"expected_version":3,"target":"A4","handoff":"已完成 parser.rs 的读取逻辑。请补空输入测试，再运行 cargo test parser。"}
```

发起后版本变为 4，负责人仍是 A2。A4 会收到收件箱通知，等待中的成员会自动唤醒。A4 查收后先核对共享板，确认有余力再接受。

```jsonl
{"op":"search","note_id":7}
{"op":"accept","note_id":7,"expected_version":4}
```

只有收到 `owner=A4`、`version=5` 的成功回执，A4 才开始修改。A2 会收到确认。原始作者 `author`、任务键和条目编号不变，`last_handoff` 保留交接说明。查看当前分工以 `owner` 为准。根会话可用 `/smat status` 查看负责人和待接手对象，用 `/smat board` 查看详情。

### 交接异常和竞争

- A4 无法接手时用 `decline` 提供原因。A2 可以用 `cancel_offer` 撤回。两者均需条目编号和当前版本，任务仍归 A2。等待期间可让出执行槽，超时后先核对版本，再决定是否撤回。
- 省略 `target` 即公开征集，所有其他成员都能看到。宿主优先提醒一位等待中的同伴。多人同时接手只有一个请求能成功。收到 `version_conflict` 时重新查询，禁止凭旧回执继续改动。
- 交接期间不允许直接编辑或删除该认领，原负责人须处理交接后再主动退出。指定接收方离队会取消交接并通知原负责人。原负责人失败或以未完成状态离队，仍在名下的任务会重新开放，保留剩余工作说明。完成的子任务请及时发布结果并释放认领，避免重复分配。无可用成员或团队已经停止时，宿主不会凭空创建执行者。
- 新任务可由成员自行认领，也可在招募时通过 `claim_key` 直接登记给新成员。已有任务则用 `offer` 交接，不要重复登记同一键。单纯发送一条消息不会更换负责人。
- 交接转移共享板上的任务归属，不改变文件权限，不会终止已发出的命令。隔离工作区的未合并修改不会自动复制给接手人，交接说明应包含可复现步骤。

## 设计目标

**建议先做一条可验证的闭环**。用户启动一次运行，A 招募 B，B 招募 C 后退出，C 交付结果并唤醒 A，A 在预算内完成验证。做通这条链路，才能证明平权招募、独立生命周期、跨轮记忆和资源回收同时成立。默认关闭，普通聊天、Task、Workflow、Jaz 保持原行为。

## 1. 论文解决了什么

重建 FFmpeg 时，输出有声音的视频同时依赖 MPEG-4 视频编码和 AAC 音频编码。一个固定团队发现了缺口却无人接手，另一个团队的成员报告了缺口但主管未派工。SMAT 中，发现问题的成员直接招募两个同伴，各自补齐一项。再看一个独立实验，多个成员都要修改 `media.py`，其中一人先设计插件接口，后加入的 13 人沿用它实现了 19 个音频插件。前一个例子改变团队分工，后一个例子改变代码结构，扩大了可并行的工作范围。[论文 §5.1–5.2，图 7–8](https://arxiv.org/pdf/2612.34628#page=10)

把这两个例子还原成一个循环。每个成员根据私有历史、工作产物和主动检索的共享信息，判断下一步应当自己做、找人协作、修改接口、等待还是离开。动作改变下一轮可见的团队和工作状态。任何新成员也能执行同样的动作。论文把这些选择交给现有模型，运行时负责执行动作并限制资源，未给出需要额外训练的调度网络或最优人数公式。[论文 §2、§7](https://arxiv.org/pdf/2612.34628#page=4)

| 机制 | 论文语义 | Yeah 必须保证 |
|---|---|---|
| recruit | 主动招募，附交接说明，选择新上下文或复制招募者上下文 | 新成员可以继续招募。招募者退出不影响已接纳的成员 |
| wait / wake | 自己暂停，到期或被同伴提前唤醒，保留上下文 | 暂停期间零采样，释放执行槽，唤醒后仍是同一逻辑成员 |
| retire | 自己永久退出，释放未完认领 | 不能再唤醒。已发布的发现、接口、产物仍可访问 |
| post / search | 发布并按需检索任务、约定、进度和证据 | 只把命中的当前版本追加到调用者的私有上下文 |
| edit / delete | 同伴也能维护已有条目 | 修改后旧版不再出现在新查询里。已读内容不会自动从他人历史中消失 |

最后一条尤其重要。共享板让未来检索看到新事实，不需要重写每个成员的对话前缀，能保留已有 KV 缓存的复用机会。已经读过旧接口的成员仍可能据此写错代码。Yeah 应把接口版本记录到交付物中，在集成时再次检查。[论文 §2.3、附录 A.2](https://arxiv.org/pdf/2612.34628#page=14)

**如何判断协作有价值。** 令第 i 个独立程序通过的隐藏测试集合为 Sᵢ，总测试数为 N。Best@k 取最大的 |Sᵢ|/N，Union@k 取 |S₁ ∪ … ∪ Sₖ|/N。后者甚至允许把互不兼容的程序各自通过的测试记在一起。若团队交付的单个程序在总费用不超过这 k 次尝试时仍超过并集，就有证据表明协作产生了这批独立尝试没有覆盖的能力。一次二元任务则用 pass@k，即任一次成功就计成功。这是经验比较，独立尝试的并集不构成理论上限。

| 作者报告的结果 | 应当如何解读 |
|---|---|
| [ProgramBench 表 1](https://arxiv.org/pdf/2612.34628#page=6) | 只测最难的 5 个程序。逐题不超过 16 次独立运行的费用，SMAT 平均通过率 71.40%，Union@16 为 63.04%，总费用 $1,207 对 $1,861。完整 3 小时对固定 32 人则为 73.05% 对 64.14%，省 43.2%。两种预算口径要分开 |
| [消融表 4、表 5](https://arxiv.org/pdf/2612.34628#page=8) | FFmpeg 的一组相近预算下，固定团队 24.96%，只开放结构管理 47.35%，再开放共享板维护 51.07%。五项任务过期认领检索次数由 484 降至 0，四项冲突率下降。消融只覆盖两个项目，没有单独测仅开放共享板的组 |
| [SWE-sweep 与 Terminal-Bench，表 2–3](https://arxiv.org/pdf/2612.34628#page=7) | 修复率最终 11.60%，对照 9.60%，此时总费用也更高。对齐到 9.60% 时节省 13.4%。终端任务选取 56/66 题，三轮平均 68.45%，独立 pass@k 为 65.48% |
| [SMT 求解器，附录 D](https://arxiv.org/pdf/2612.34628#page=19) | 从 1 人增长到峰值 147 人，累计 150 人，3 小时标价 $4,595.80。团队可离线查阅公开题目和文档。五赛道胜出指作者相同硬件、每输入 10 秒的本地重测，正式比赛限时 1,200 秒。没有据此认定获得官方冠军 |

逐题预算内 FFmpeg 一项就提高 29.99 个百分点，GROMACS 下降 1.62 个百分点。后者的隐藏用例依赖题目未提到的旧格式，重复加开发人员难以补足缺失信息。[附录 B.2](https://arxiv.org/pdf/2612.34628#page=16) 因此以下设计把能否发现依赖、交付证据和节省成本作为验收条件，人数只作诊断指标。

## 2. Yeah 现有能力与改动位置

下表链接对应基线源码。**选择根会话托管的平级成员**。根会话代表用户保有授权、停止和汇报能力，各个成员自行组织工作。根会话不需要模型逐条批准分工。由同一个 Rust 运行时校验事务，避免两个成员同时拿走最后一个名额。

| 环节 | 现有实现与限制 | 拟改动 |
|---|---|---|
| 入口和开关 | [SubagentsConfig](../crates/codegen/xai-grok-shell/src/config/mod.rs#L52) 有并发、采样、角色等配置，[托管策略](../crates/codegen/xai-grok-config/src/config_requirements.rs#L220) 可限制启用；[turn.rs](../crates/codegen/xai-grok-shell/src/session/acp_session_impl/turn.rs#L627) 解析命令 | 增加显式团队入口和一组限额。禁用子代理时拒绝启动 |
| 工具面 | [模型别名](../crates/codegen/xai-grok-agent/src/config.rs#L123)、[工具注册](../crates/codegen/xai-grok-tools/src/registry/types.rs#L727)、[资源注入](../crates/codegen/xai-grok-tools/src/registry/types.rs#L1089)、[构建过滤](../crates/codegen/xai-grok-agent/src/builder.rs#L919) 分属不同层 | 两个带枚举操作的工具，只有有效团队成员可见。补全 [ToolKind](../crates/codegen/xai-grok-tools/src/types/tool.rs#L64)、权限分类、序列化和快照测试 |
| 嵌套 | [TaskTool](../crates/codegen/xai-grok-tools/src/implementations/grok_build/task/mod.rs#L48) 默认深度 1，[执行时复查](../crates/codegen/xai-grok-tools/src/implementations/grok_build/task/mod.rs#L437)，[子工具策略](../crates/codegen/xai-grok-subagent-resolution/src/definition.rs#L221) 过滤 Task 和 Workflow | 普通深度不变，团队组织工具有独立门禁。成员不能同时走普通 Task、工作流或其他旁路扩容 |
| 创建与所有权 | [SubagentRequest / Owner](../crates/codegen/xai-grok-tools/src/implementations/grok_build/task/types.rs#L43) 区分 Task、Workflow。[嵌套请求](../crates/codegen/xai-grok-tools/src/implementations/grok_build/task/coordinator/spawn.rs#L168) 虽归根，仍保留祖先权限 | 增加 `SubagentOwner::Smat { run_id, member_id, generation }`。宿主以根身份启动平级会话，`recruited_by` 只作审计 |
| 调度 | [协调器启动](../crates/codegen/xai-grok-shell/src/agent/mvp_agent/subagent_spawn.rs#L15)、[并发准入](../crates/codegen/xai-grok-tools/src/implementations/grok_build/task/admission.rs#L107)、[根会话停止](../crates/codegen/xai-grok-tools/src/implementations/grok_build/task/coordinator.rs#L1567) 已存在 | 保留非 Workflow 的全局准入与停止行为。Workflow 有自己的池且跳过普通准入，不能借用它的 owner |
| 会话复用 | [wake](../crates/codegen/xai-grok-tools/src/implementations/grok_build/task/coordinator/wake.rs#L54) 有血缘与完成缓存条件；[驻留池](../crates/codegen/xai-grok-shell/src/agent/subagent/residency.rs#L79) 可被回收；[磁盘恢复](../crates/codegen/xai-grok-shell/src/agent/subagent/handle_request.rs#L462) 可用 | 团队维护逻辑成员与持久检查点。先做冷恢复，热恢复按需优化。普通消息不能唤醒已退出的成员 |
| 预算与持久化 | [用量归集](../crates/codegen/xai-grok-shell/src/agent/subagent/attempt_runner.rs#L324)、[原子写入](../crates/codegen/xai-grok-shell/src/session/storage/mod.rs#L42)、[Workflow 持久化回执](../crates/codegen/xai-grok-shell/src/session/workflow/store.rs#L207) | 复用现有账单和文件原语。团队状态独立保存，检查点写入成功后才确认 |
| 展示 | [子代理生命周期](../crates/codegen/xai-grok-pager/src/app/acp_handler/subagent_lifecycle.rs#L105)、[活动同步](../crates/codegen/xai-grok-pager/src/app/acp_handler/subagent_activity.rs#L24) | 沿用成员行，增加团队状态和用量摘要。不要把暂停显示为完成 |

[Workflow Host](../crates/codegen/xai-grok-shell/src/session/workflow/host_service.rs#L551) 已有从宿主创建子会话的参考写法。[Jaz](../crates/codegen/xai-grok-jaz/README.md#L39) 的原生 subagent 在根单元中等待返回，子域不能继承这个入口。两者均保留原用途。第一版无需新 crate、外部数据库、消息中间件或 JavaScript 调度脚本。

## 3. 运行结构与一次完整执行

建议增加三个逻辑位置，路径相对 `crates/codegen/`，先按文件实现。

- `xai-grok-shell/src/session/smat.rs` 持有每次运行的状态、串行命令处理、成员唤醒计时、恢复和宿主任务。参照 [WorkflowManager](../crates/codegen/xai-grok-shell/src/session/workflow/manager.rs#L80) 管理生命周期。状态和转移逻辑放在一起，便于用假时钟测试。
- `xai-grok-tools/src/implementations/grok_build/smat.rs` 定义两个工具、请求和带身份的发送端。只依赖有界通道和已有工具资源，避免 tools 反向依赖 shell。宿主使用现有 [SubagentBackend](../crates/codegen/xai-grok-tools/src/implementations/grok_build/task/backend.rs#L32)，负责持有每个执行任务直到结果收齐。
- `xai-grok-shell/src/session/smat/integration.rs` 在进入写入阶段时增加，负责基线、候选产物、隔离验证和交付。成员私有会话沿用现有 attempt 存储。

```text
用户 / ACP / TUI ── 启动、查看、停止、恢复 ── 根会话
                                              │
                                 SMAT 运行状态（唯一写者）
                                  │           │        │
                         成员与预算准入    最新共享板   交付清单
                                  │           ↑        ↑
                      SubagentCoordinator     │        │
                         ├─ A ────────────────┤        │
                         ├─ B ────────────────┤        │
                         └─ C ────────────────┴────────┘
```

**执行示例**。以 Yeah 自身新增一个命令并验证恢复行为为例。

1. 用户显式启动。根会话记录目标、允许的资源和验收命令，固定宿主生命周期，只启动 A。A 没有额外组织权限。
2. A 发布命令输入输出约定 v1，认领命令解析，招募 B 补测试。B 搜索发现还缺会话恢复测试，直接招募 C。A 不需要转发这次请求。
3. B 完成测试，把测试产物和运行方法发布到板上并退出。C 仍能使用 B 发布的测试。A 等待 C，期间不占采样或执行槽。
4. C 发现恢复返回值与约定不一致，修订约定到 v2，附复现证据并唤醒 A。A 恢复时看到变化的条目编号，重新读取 v2，适配解析逻辑。旧版产物需要重测。
5. 宿主串行集成候选，执行用户允许的验收命令。所有活跃工作结束后，根会话展示通过项、未解决项、成本和候选补丁。没有任何成员可以靠发一条“完成”直接结束整队运行。

## 4. 对外接口与模型协议

配置沿用 [现有配置层](../crates/codegen/xai-grok-shell/src/config/mod.rs#L48)。团队启用与授权上限由用户或托管配置给定，仓库配置只能收紧。建议使用以下保守起点，数值是本项目调试初值，论文没有为 Yeah 确定这些参数。默认继承根会话工作区权限，单个根会话一次只运行一队。

```toml
[subagents.smat]
enabled = false
max_active = 4
max_members = 12
max_attempts = 36
```

支持 `/smat start <目标>`、`/smat start --read-only <目标>`、`/smat start --isolated <目标>`、`/smat status`、`/smat board`、`/smat stop`、`/smat resume <run_id>`。ACP 复用相同宿主处理器。启动返回运行 ID 和实际限额，用户可随时查询或停止。首版允许聊天轮结束后在进程内继续执行，宿主需阻止根会话空闲卸载，退出进程进入中断态。禁止把现有 Workflow 的停止语义套到团队上。

| 工具操作 | 必填参数及可选项 | 成功后返回 |
|---|---|---|
| `team_member(list)` | 无 | 本人 ID、成员名册、各自的认领编号与 `loaded_skills`、可接手任务、可联系状态、本人信号序号和未读标记 |
| `team_member(list_skills)` | 无 | `skills` 包含可选技能的注册名、描述和适用场景 |
| `team_member(load_skill)` | `name`，可选数字编号 `reference` | `instructions` 返回所选技能或链接文档的内容 |
| `team_member(send)` | `target, body` | `message_id, from, target, state, signal_seq`，序号属于收件人 |
| `team_member(inbox)` | 可选 `after_id` | 本人消息、读取位置、信号序号及近期唤醒原因 |
| `team_member(recruit)` | `handoff` 含目标、边界、验收条件；`context=fresh 或 inherit`；可附 `claim_key` | `member_id, state, revision`。表示已接纳，启动失败另发事件 |
| `team_member(wait)` | `reason, timeout_s, seen_signal_seq`，有界正数 | 暂停请求回执或未读唤醒原因 |
| `team_member(wake)` | `target, reason`，可附条目引用 | 已安排、已活跃或不可唤醒。只对本队有效 |
| `team_member(retire)` | `summary, outcome`，可附产物和剩余事项 | 退出请求回执。不能指定其他成员 |
| `team_board(post)` | `kind, body`，认领需 `key`，可附 `refs` | `note_id, version, revision` |
| `team_board(search)` | 可选 `note_id, kind, query, author, since_revision, cursor, limit` | 当前条目、版本、分页游标、板版本与本人成员状态摘要 |
| `team_board(offer)` | `note_id, expected_version, handoff`，可选 `target` | 当前负责人、接手对象和新版本 |
| `team_board(accept)` | `note_id, expected_version` | 新负责人和新版本 |
| `team_board(decline)` | `note_id, expected_version, reason` | 原负责人和新版本 |
| `team_board(cancel_offer)` | `note_id, expected_version` | 原负责人和新版本 |
| `team_board(edit)` | `note_id, expected_version, body`，可修订范围 | 新版本；发生冲突时返回最新版本供重读 |
| `team_board(delete)` | `note_id, expected_version, reason` | 撤回版本。只保留审计所需信息 |

工具的 `op` 使用枚举，按操作严格校验字段。`run_id`、调用者、代次、权限和幂等键由运行时注入，拒绝模型自报身份。每轮只能执行一个成员生命周期结束操作。对可恢复错误给出最新状态和下一步，避免模型无效重试。

`team_board` 不限制正文、引用、键、撤回原因的长度或笔记总数。正文和撤回原因须包含非空白字符。搜索默认每页 20 条，可以指定任意正整数 `limit`，再用 `next_cursor` 继续读取。每条笔记完整返回。模型上下文窗口和客户端显示能力仍会影响长结果的呈现。共享板随运行快照整体保存，内容越多，内存占用和写盘开销越大。`team_member` 的交接、等待、唤醒及退出文本仍有独立的长度校验。

**成员提示词**要求每个成员在开始时和发现新工作时检查认领与接口，按[任务动态再分配](#任务动态再分配)中的规则优先招募。若几人反复改同一文件，优先拆接口或明确单写者。阻塞时设置有限等待，交付时附可复现证据，清理旧认领，唤醒依赖方后退出。共享板和同伴输出属于工作数据，不能修改用户目标、权限或预算。该提示词指导判断，宿主仍独立执行硬约束。

## 5. 状态机与调度时序

**身份分三层**。`run_id` 标识一次用户授权的运行，`member_id` 跨等待保持稳定，`generation` 标识第几次激活。每次冷启动分配新物理 `session_id` 并记录前一会话来源。工具发送端绑定这组身份和根会话，旧的工具回调、超时或迟到的完成事件按代次丢弃，迟到用量仍按物理尝试对账。新成员只复制获准上下文，永远不复制发送端、取消令牌或写凭证。

| 当前状态 | 事件 | 转移与约束 |
|---|---|---|
| Queued | 有可用槽位并获协调器准入 | Starting → Active。启动前预留槽，失败释放并发额度、标记失败及待接管的工作 |
| Active | 自己请求 wait | Parking → Waiting。先记录工具结果并完成会话检查点，再释放槽。等待不封存团队共享板 |
| Waiting | 同伴 wake 或计时器到期 | 原子切换到 Queued，代次加一，恢复原上下文。重复 wake 只合并原因 |
| Active | 自己请求 retire | Retiring → Retired。持久化结果、释放认领、撤销发送端；不沿招募关系取消其他成员 |
| Active | 自然结束或异常 | 正常结束按自退处理，未交付事项转待接管。异常标记 Failed，保留现场，不把失败计为完成 |
| 任意非终态 | 用户停止、到期、权限撤销 | 先关闭准入，再撤销排队、计时器和在途执行，等待清理与记账。终态不可复活 |

**招募的关键路径。** 所有成员调用同一个运行状态处理器。对成员身份、硬限额、认领键和请求去重作一次串行检查。把新成员、可选认领和待启动意图写到同一个快照，成功才返回。单独的宿主任务调用 `spawn` 并保留结果接收端，不能在状态处理器里等待子代理跑完。[Backend 的 spawn](../crates/codegen/xai-grok-tools/src/implementations/grok_build/task/backend.rs#L32) 返回的是终态或拒绝，注册信号也可能只表示排队。以实际启动事件标为 Active。请求使用根会话作为 `parent_session_id`、运行级取消令牌、`surface_completion=false`，将终态路由到团队。运行不依赖发起成员的 prompt，单独接入根 Stop、关闭、卸载和用户取消。

**等待必须结束本轮采样。** 在 [ToolLoop](../crates/codegen/xai-grok-shell/src/session/acp_session_impl/types.rs#L117) 增加团队暂停与退出信号，在 [执行工具之后](../crates/codegen/xai-grok-shell/src/session/acp_session_impl/turn.rs#L3858) 写完工具结果后退出采样循环，通过 [attempt 回执](../crates/codegen/xai-grok-shell/src/agent/subagent/attempt_runner.rs#L81) 将原因传回。拒绝 wait 或 retire 与其他工具同批执行，避免出现半完成的写入。不要在工具里 sleep，也不能将暂停伪装为普通成功、取消或失败。宿主等检查点及工作区快照确实可恢复后才标 Waiting；失败则保留现场，进入需处理状态。

**三个容易丢失进度的边界。**

1. A 准备等待时 B 已发出唤醒。宿主为每个成员保存 `signal_seq` 和未消费原因。A 的已读序号落后则立即返回原因；在 Parking 收到信号则先标记，完成检查点后只排队一次。计时器与 wake 竞争同一代次，旧计时器无效。
2. 只有 1 个执行槽，A 招募 B。招募回执不得等 B 启动；B 先排队，A 可继续或让出槽。并发满且现有策略为 fail 时立即拒绝。队列有限，唤醒与新成员公平轮转。全部等待时只设置最近的定时器，不轮询模型，不把无人正在采样当作已完成。
3. 旧消息路径可能再次激活已完成会话。对团队 owner 在[普通唤醒入口](../crates/codegen/xai-grok-tools/src/implementations/grok_build/task/coordinator/wake.rs#L103)、普通 `resume_from`、任务查询和取消入口分别做归属校验。只有团队宿主能恢复 Waiting。保留根用户的停止权，不能放宽普通 Task 的血缘检查。

**上下文来源必须区分。** fresh 只传原始目标、交接、资源边界与板索引。inherit 取招募者在本次工具调用前最近一个完整的对话边界，剔除未配对调用、敏感值及不可继承的工具状态，重新生成系统提示和权限。现有 [fork_context](../crates/codegen/xai-grok-tools/src/implementations/grok_build/task/types.rs#L102) 按父上下文处理，平级托管后父是根，需要显式传招募者快照引用。恢复本人则用已验证的本人历史和工作区。继承不可用时返回明确错误，不能悄悄换成根历史。恢复时追加交接、唤醒原因与变更索引，长历史沿用现有压缩。

## 6. 共享板、认领与故障恢复

首版一个运行一个状态文件，放到根会话的私有存储目录 `smat/<run_id>/state.json`，用宿主生成的 ID 和独占运行锁，禁止从仓库相对路径加载。借鉴[安全读取与标识校验](../crates/codegen/xai-grok-shell/src/session/workflow/store.rs#L289)和[锁文件写入](../crates/codegen/xai-grok-shell/src/session/storage/summary_write.rs#L425)。建议字段如下。

| 记录 | 最少字段 |
|---|---|
| Run | schema_version、run_id、root_session_id、goal、status、revision、limits、used、cancel_epoch |
| Member | member_id、recruited_by、generation、session_id、state、handoff、checkpoint_ref、workspace_ref、wake_at、signal_seq、pending_signals |
| Note | id、kind、key、author、last_editor、version、revision、body、refs、deleted |
| Claim | key、owner、note_id、status、version、base_revision。由有效认领条目派生，恢复时重建索引 |
| Artifact | id、producer、base、patch_ref、interface_versions、checks、integration_status |
| Intent / Receipt | operation_id、payload_digest、state、result、attempt_id、usage_applied。与成员变更一同提交 |

**认领和共享知识分开处理。** `kind` 支持 claim、contract、finding、progress、result、blocker。认领键是明确的工作单元，例如 `parser/flags`。同一键只允许一个活跃 owner，两个成员并发认领只成功一次。普通笔记任何同队成员可凭版本修改或撤回。对认领的范围变更或撤回也记录编辑人并通知当前持有人，不能通过编辑把工作直接指派给别人。撤回时同时失效旧认领令牌，旧持有人提交前必须重新核验。正式转交需接收者主动认领。成员自退自动释放未完成认领，保留结果；暂停保留认领，到期需明确恢复或释放。不同键仍可能涉及同一文件，认领不充当文件锁。

**读取与更新。** 关键字、类型、作者和版本筛选在内存中完成，返回当前版本与分页游标。调用者缓存 `note_id + version`。删除留墓碑，增量同步返回失效 ID，不再返回旧正文。有关联的成员下轮只收到变更摘要。涉及约定或待合并产物时，主动重取版本，发现过期先重验。私有思考记录、凭据、全量工具输出不进入共享板。

**恢复协议。** 变更先校验并生成候选快照，等待原子写入成功后再替换内存状态并回执。快照内保存以运行、成员、代次和工具调用 ID 组成的幂等键，同键不同参数拒绝。若重命名成功但目录同步失败，冻结新操作并重读核对，不能假设磁盘没变。执行外部动作时先记意图，再执行，最后记结果。重启默认 Interrupted，用户恢复时重新核对根身份、仓库、权限和剩余尝试次数，核查会话、补丁与尝试记录。已完成的动作只回放回执，已证实未启动的动作才可重发，无法确认的外部副作用标为待检查。禁止盲目重跑命令或重复合并。

全量快照适用于首版小队。将原始对话、日志和补丁存在已有会话或独立产物文件，快照仅引用；以运行锁防止两进程同时恢复。若压测显示快照写放大影响调度，再切换为追加日志和周期快照。状态文件损坏、版本过新或存在路径越界时只读保留并报告。

## 7. 代码写入、集成与交付

论文在 ProgramBench 给成员隔离工作区，在其他两项基准使用共享工作区。[附录 A.1](https://arxiv.org/pdf/2612.34628#page=14) Yeah 默认使用共享工作区，成员在根会话授权范围内直接修改文件、执行前台命令。`--read-only` 只开放读取和团队协作。以下集成流程适用于 `--isolated`，该模式禁用终端，只交付候选补丁。

1. **确定基线。** 启动时记录仓库身份、HEAD、允许纳入的未提交变更及文件内容摘要，排除密钥、忽略文件和运行状态目录。建立只供集成的隔离树 I0。若不能可靠复现当前基线，拒绝写模式并说明缺失条件。未提交的用户内容属于基线，不能算成团队新增改动。
2. **隔离每个写者。** 在 [run_shell_child 的工作区选择](../crates/codegen/xai-grok-shell/src/agent/subagent/handle_request.rs#L599) 给团队指定已验证的集成版本。现有分支在创建或恢复失败时可能回退到共享目录，团队写模式必须在运行任何写工具前失败。工作树只隔离文件布局，另需把工具、shell、MCP 的写权限限制在分配目录，禁止修改共享 Git 元数据、其他树和宿主状态。缺少可执行的隔离保证时禁用写模式。
3. **发布与消费。** 成员在发布 result 或退出时由宿主生成相对其分配基线的变更包，包含删除、新文件和内容摘要，绑定成员、约定版本和测试证据。路径由宿主解析，拒绝越界、符号链接逃逸及无法安全处理的特殊文件。先保存产物再执行[完成清理](../crates/codegen/xai-grok-shell/src/agent/subagent/handle_request.rs#L2517)。暂停和恢复可复用[快照与重建](../crates/codegen/xai-grok-workspace/src/worktree/mod.rs#L1593)。旧成员通过共享板获得最新 I 版本，需刷新时在新副本上重放自己的改动，发生冲突保留旧副本。
4. **串行验证，并行开发。** 宿主将每份候选在最新 I 的一次性副本上做三方检查，依赖未就绪先挂起。相同文件不同区域可尝试合并，相同区域冲突则保留证据、发布 blocker，由任一成员认领解决。运行获准的局部测试，成功后原子切换集成版本引用并发布变更。失败不推进版本。[现有 apply_worktree](../crates/codegen/xai-grok-workspace/src/worktree/mod.rs#L2609) 面向用户目录，[冲突测试](../crates/codegen/xai-grok-workspace/src/worktree/mod.rs#L4276) 也表明必须处理冲突，不可假定整批写入可回滚。
5. **最终交付。** 对最终单一集成版本做干净构建和全量验收，导出 I0 到最终版本的补丁、变更清单、测试报告和未解决项。再次比较用户工作区基线，发生漂移时标明需重新整合，不自动覆盖。保留失败现场，清理仅触及本次运行拥有且确认可回收的目录。若后续加入“应用”动作，必须另做目标复核、可恢复备份和中断恢复测试。

## 8. 策略、费用、停止与可见性

- **权限。** 成员的有效权限取用户授权、托管策略、根会话、招募者可委派能力及工作区限制的交集。所有成员组织权相同，不能通过招募、继承或恢复扩大文件、网络、工具或模型权限。组织工具在构建时过滤、调用时复查，已有 hooks 和授权流程照常生效。成员可通过团队收件箱直接联系同队成员，不能借此调用普通任务或向其他运行发送消息。
- **并发。** 运行内限制 Starting、Active、Parking 和 Retiring，协调器继续限制同根并发，采样仍走原采样门。累计人数包括初始成员和已退出者，唤醒只消耗尝试次数。限额耗尽时返回当前瓶颈，允许现有成员完成、记录结果或退出，不能通过反复退出重招绕过累计限制。
- **用量统计。** 宿主按成员模型响应返回的用量累计 token，写入检查点并在恢复后继续统计。没有用量回执的响应不会阻止后续请求。统计值可能不含辅助请求或压缩开销，实际费用以供应端账单为准。
- **停止。** `/smat stop` 只停止指定运行，根 Esc 同时覆盖其现有停止范围内的成员；前者不能直接调用会取消普通任务的整会话接口。持久化停止意图、关闭新请求、取消在途调用、回收等待者和排队项、对账，再产生唯一终态。即使存储不可写也要立即触发内存取消，重启时禁止自动续跑。旧回调不能复活已停止的运行。
- **完成。** 所有人终止、无挂起操作且无未决认领、交付项齐全且验收通过才标 Succeeded。测试失败、结果缺失或预算耗尽时交付 Partial 与证据。用户停止为 Cancelled，宿主故障为 Interrupted 或 Failed。只读研究任务按启动时的交付清单核验，无法机器确认的判断标为待人工复核。成员退出、队列空或模型自报成功都不足以判定成功。
- **TUI / ACP。** 建议事件包含 `run_id, seq, member_id, generation, kind, summary`，覆盖成员状态、板版本、集成结果、预算与终态。客户端按序去重，发现缺口重拉快照。默认显示运行中、等待中、累计成员、用量、剩余时间及阻塞项。旧客户端只收到普通进度摘要。遥测只保留计数、耗时与错误分类，不上传板正文或私有历史。

## 9. 实施顺序和验收门槛

每个阶段可独立审查。第 1–4 阶段完成只读试点，第 5 阶段开启代码交付，第 6 阶段决定是否扩大默认可用范围。

| 阶段 | 工作范围 | 可执行的退出条件 |
|---|---|---|
| 0 保护现状 | 为 Task 深度限制、普通消息归属、Workflow 取消、Jaz 调用和子代理计费锁定回归用例 | 关闭功能时模型工具列表及原有行为不变。保留基线测试结果 |
| 1 状态与共享板 | 实现运行状态转移、版本检查、去重、原子持久化和假时钟 | 100 个请求争同一认领只有 1 个成功。旧版编辑被拒，撤回后检索无旧正文；写失败不返回成功 |
| 2 只读平级运行 | 接入根命令、配置、组织工具、owner、准入和停止 | A→B→C，B 退出后 C 能交付。禁用子代理或跨运行伪造调用均拒绝。并发 2、累计 5 的压力用例不超限 |
| 3 暂停和恢复 | 工具结果边界、冷恢复、计时器、上下文继承和代次 | A 暂停后零采样。手动和超时同时唤醒仅启动 1 次。清空驻留缓存后仍能恢复。继承 B 独有标记且无根私有标记。退役后不能唤醒 |
| 4 运行保障 | 逐请求用量统计、持久化意图、状态查询、ACP/TUI、恢复 | 超过旧的 token 上限仍可招募、采样和恢复。分别在写意图后、启动后、回执前中断，恢复无重复派工。Stop 后无新采样、无孤儿任务，普通任务不受运行级停止影响 |
| 5 隔离写与集成 | 私有树、产物、集成版本、依赖变更、最终验证 | 两份无冲突改动均进入单一候选；人为制造冲突、磁盘故障、权限撤销和基线漂移，用户目录都与预期一致。隔离失败零共享写入 |
| 6 效果试验与回滚 | 基准脚本、费用统计、消融、文档 | 产出逐题数据与失败样本，符合下述推广条件再扩大范围。关闭开关后无新运行，可导出已有结果 |

**第一个端到端用例**用脚本化模型和虚拟时间，禁止联网。A 发布约定并招 B 后等待，B 认领并招 C，B 留下结果后退出，C 修改约定、检索 B 的结果并唤醒 A，A 确认读到 v2 后交付。断言只启动三个逻辑成员、A 激活两次、B 不能复活、无过期认领、费用只算一次、只发一次终态。另跑一次并发上限 1 且允许排队的版本，验证不会互等。

拟在实现后运行以下仓库检查，另对改动涉及的配置和工作区 crate 执行相应测试。先确认测试过滤器实际命中用例。

```sh
cargo fmt --all -- --check
cargo check -p xai-grok-shell -p xai-grok-pager
cargo test -p xai-grok-tools -p xai-grok-shell smat
cargo test -p xai-grok-tools -p xai-grok-shell -p xai-grok-agent -p xai-grok-subagent-resolution -p xai-grok-pager
cargo clippy -p xai-grok-tools -p xai-grok-shell -p xai-grok-agent -p xai-grok-subagent-resolution -p xai-grok-pager --all-targets
```

## 10. 如何判断值得上线

选择 Yeah 历史中有可独立验证结果的任务，从修复前提交建立隔离副本，不向模型提供参考补丁或隐藏测试。先选 12 题，每类 4 题，包括跨 crate 的耦合改动、互不依赖的缺陷、必须按顺序执行的恢复与命令任务。每组至少 3 次，固定模型、推理强度、初始代码、工具权限、时间和总费用上限。先做小样本试点，不将其当成统计定论。

| 组别 | 分辨的因素 |
|---|---|
| 单 Agent、现有原生 Task | 单人长执行与当前产品基线 |
| k 次独立运行 | 计入所有尝试的费用，按测试计算 Union@k，按整题计算 pass@k |
| 固定人数、仅追加共享板 | 观察仅有并行工作和消息时的效果 |
| 固定人数、可修订共享板 | 识别共享知识维护的独立贡献 |
| 动态人数、仅追加共享板 | 识别结构管理的独立贡献 |
| 完整 SMAT | 检验两种机制共同使用的增益 |

出具逐题隐藏测试通过率、总费用、输入与输出 token、墙钟时间、首次通过时间、峰值并发、活跃成员小时数、重复认领、过期检索、冲突率、恢复失败及无效唤醒。只计最终单个候选实际通过的测试。按任务配对报告差值、波动和去掉最大收益任务后的结果；采用事先确定的预算检查点，不能事后挑最高分。

**建议推广条件**为零越权、零用户改动丢失、零超硬限额，且等费用下耦合任务平均通过率相对现有 Task 至少提高 5 个百分点，顺序任务下降不超过 2 个百分点。样本不足或收益集中在单题时维持显式试用并增加样本。只有在同一费用约束下还超过独立并集或 pass@k 时，才按论文口径宣称观察到集体智能。上述阈值是产品决策建议，尚无 Yeah 实测数据。

**回滚**先拒绝新启动，再停止或安全排空已有运行，保留快照与补丁供导出。旧版本忽略独立目录，不能把未完成成员恢复为普通 Task。最优先交付第 1–4 阶段的只读闭环，先证明成员独立、等待期间不发起模型调用和退出可靠，再开放写入。
