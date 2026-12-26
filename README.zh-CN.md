[English](README.md) | 简体中文

# entryplug · 插入栓

## 大白话

EntryPlug 是给 AI 编码 agent（Claude Code、Codex 与 Antigravity）加装的一层治理底座：一个纯 Rust 单文件命令行（`plug`）加一个只读 MCP 服务器（零 Python 或运行时依赖）。你把自己的规则、事实与过往判断写进个人仓库，agent 通过 MCP 检索并据此工作；EntryPlug 的职责是防止 agent 擅自改写它们，也防止它不问一声就以你的名义往外发东西。

两条边界由代码强制执行，不靠提示词：

- **受保护文件。** 跨三驾驶员统一的 `PreToolUse` 工作区暴走锁、Claude Code 的 `permissions.deny` 与 Git `pre-commit` 钩子三层共同拦截对规则、事实、`plug.yaml` 及已登记装备的编辑与提交。agent 只能写一份 Unified Diff 改装申请，只有主人能批准落地。
- **对外动作。** 同一个 `PreToolUse` 钩子（`plug gate pretool`）拦截常见对外写命令（`git push`、`gh`、HTTP POST、邮件、发布与发送类工具），已在 Claude Code、Codex 与 Antigravity 实机验证。它是绊线，不是沙箱：名单之外的代码仍可访问网络。
- **可观测性。** 每次门禁拦截、检索与引文核验都写入按日轮转的本地日志；`plug review --otel` 可导出兼容 OpenTelemetry 的 OTLP/JSON 会话追踪，并汇总拦截率、检索延迟与引用核验率。

实测数据（详见[怎么衡量](#怎么衡量)）：单文件 release 二进制 **3.15 MiB**（生产 Rust 代码 **3,700 行**）；公开 50 题黄金集 recall@10 为 **0.98**（零外部中文分词器）；封锁、并发热索引与防泄露棘轮在 `cargo test --offline` 中全部通过。私有盲测中，带 EntryPlug 的回答在四个不同模型上各自 6/6 全胜（单一评委、作者自选题，局限见下文）。

本文其余部分沿用项目自己的词表：agent 叫**驾驶员**，个人规则与记录叫**素体**，专用工具叫**装备**，两条封锁叫**暴走封锁**和**出击封锁**。

---

entryplug 是一根插栓，它让编码 agent 从某一个人写下的判断出发工作，却从不改写它。三种文件形状，一个只读的搜索接口，两道由机器强制执行的封锁，一个自检。它不做判断，不做编排，也不会自己学习。随附一件孙子示例装备，所以自动化验收测试和一个可复现的基准测试都能在五分钟内跑完。另附一份纯英文示例内容仓 `example-en/`（一位工程负责人的素体，加一件评审技术与供应商决策的装备 `adr`）：机器认的每个章节名和标记都有中英两种写法，用哪种都行，也可以混用（D103，对照表在 `docs/SHAPES.md`）。这是我自己在用的东西。它不是一个通用产品。

*entryplug 是任何驾驶员（Claude Code、Codex 或 Antigravity）插入某个人的**素体**（规则、记录、记忆、事实）、用那个人的**装备**（工具）作战时所插的那根插栓。主人从不驾驶；驾驶员从不改素体。这个模式叫**素体与装备**。*

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/architecture-zh-dark.svg">
  <img src="docs/architecture-zh-light.svg" width="100%" alt="架构：驾驶员（Claude Code、Codex 或 Antigravity）向纯 Rust 单文件机器查询；机器提供只读 MCP 搜索，读取素体（规则、记录、记忆、事实）和装备（说明书与字典）。直接改受保护文件会被暴走封锁（PreToolUse 工作区锁 + deny + pre-commit）拦下。记录和 Unified Diff 改装申请交给主人，只有主人批准并写入。任何对外的动作都会被出击封锁（plug gate pretool）拦下。">
</picture>

有三样东西被衡量，用三种不同的方法，从不并成一个数：

- 检索跑在一个**公开黄金集**上，50 个用例，谁都能重跑：recall@10 是 0.98（中文 0.96，英文 1.00）。
- 用 `cargo test --locked --offline` 验证封锁、并发、会话恢复和隐私检查。实际安装的驾驶员分别跑 `plug check --contact <pilot>`。
- 一个**私有盲测**跑在主人自己的处境上，以哈希登记：盲选在全部六个处境都选了带装备的那份，对四个不同的驾驶员各自如此（95% 区间 0.61 到 1.00）。

## 它做什么（全都在机器里；内容从不在这儿）

| 命令 | 作用 |
|---|---|
| `plug index [--full] [--books]` | 用 rayon 并行遍历内容仓，校验形状，以纯 CJK 二元组 + 小写 ASCII 写入 Schema v2 `.kb/state.sqlite`（无内容双列 FTS5，标题 20× 权重）与可选冷库 `.kb/books.sqlite`；生成受上限约束（<=50 KB）的 Active-Heads `index.md`、各装备 `playbooks/INDEX.md`，并镜像说明书到驾驶员 skills 目录 |
| `plug search` / MCP `search` | 严格只读（`SQLITE_OPEN_READ_ONLY`）：多查询轮转合并、别名展开，支持 `tools` / `corpus` / `books` / `logs` / `memory` / `all` 范围，默认只返 Active Heads（`--history` 含历史被取代记录），支持 `--view compact\|spine` 及日期/系列/装备过滤。**不做重排**；MCP 永不写盘，索引过期时在结果首行显式告警 |
| `plug status [--emit] [--json]` | 开机自检（7 层：索引、素体、AT-Field、暴走封锁、出击封锁及精确 matcher 审计、Worktree 相对 `HEAD` 漂移、装备舱）外加 `.plug-off`、`Records due` 与 `Review due` 提示行。仅索引层不可用时以非零退出 |
| `plug check [--no-numbers] [--no-expire]` | 检查格式、引文、规则编号、地图页和已追踪且未改动的装备检查脚本。加 `--no-numbers` 保留数字页和握手记录，加 `--no-expire` 保留过期待批提案。单独运行 `plug check --contact <pilot>` 会写入该端四步检查结果。 |
| `plug handoff <receipt> <relative-record-path>` | 在接收方的会话中确认接手哪条记录。凭条只能用一次，先前的授权留在原会话。 |
| `plug apply <proposal>` | 仅限主人的改装审批：校验 `base` 短哈希，支持 ```diff Unified Diff（新增文件用 `base: new` 全文或 `retire` 退役），引入新 ERROR 或提交失败自动完整回滚，`--only` 原子提交并重建索引；修改 `plug.yaml` 时自动同步已装驾驶员配置 |
| `plug gate <subcommand>` | 内置原生钩子（`pretool` / `posttool` / `prompt` / `precommit` / `precompact` / `stop`）：三驾驶员统一工作区暴走锁 + 出击封锁、并发 WAL 单文件热索引 + 盲测承诺 + 快速引文核验、跨驾驶员 `prompt_hints` 与 `topic_pulse` |
| `plug trace sync` | 从 Claude Code / Codex / Antigravity 的 JSONL 会话日志按字节偏移增量抽取对话（按仓名过滤，脱敏密钥/私钥/密码/卡号/证件号，超长粘贴分流到 `粘贴/`），落盘 `logs/` 并供 `scope=logs` 检索 |
| `plug review [--since] [--topic] [--json] [--otel]` | 汇总到期决策、`topic_pulse` 热点主题与 Loop B 可观测指标（门禁拦截率与 P95 延迟、检索 P50/P95 与零命中率、实时引用核验率、按驾驶员分组），生成供主人复盘的摘要；`--otel` 导出按会话 `traceId` 串联的 OpenTelemetry OTLP/JSON spans（`--mark-reviewed` 重置计数，绝不自动改写规则或记忆） |
| `plug eval` / `plug hash` | 黄金集 recall@10（支持 YAML 与 Markdown 表，中文召回为零即 ERROR）与本地 git blob 8 位短哈希 |
| `plug init --pilot claude-code\|codex\|antigravity\|both\|all` | 幂等装配 `pre-commit`、Claude `.claude/settings.json` + `.mcp.json`、Codex `.codex/hooks.json` + `.codex/config.toml`、Antigravity `.agents/plugins/entryplug/`、内嵌地图模板（仅缺失时写入）、说明书镜像及 `work/` / `workshop/` |

两条禁令由内置原生钩子（`plug gate`）强制执行，不是靠提示词。

**暴走封锁**（不要改规则或装备，不要造新装备；改成写一条 Unified Diff 改装申请）由三层共同守门：三驾驶员统一的 `PreToolUse` 工作区暴走锁（`plug gate pretool`，覆盖文件编辑工具、shell 写命令与 `.kb/hooks/**`）、Claude Code 的 `permissions.deny`，以及 git `pre-commit` 钩子（`plug gate precommit`）。它的保护策略读自 `git show HEAD:plug.yaml`，所以在工作区把 `unprotected:` 放宽、又不把这份配置暂存，什么也换不来（2026-09-07 审计 X-01）；HEAD 里没有 `plug.yaml` 时它退回工作区并在 stderr 上明说。硬不等于密不透风：`--no-verify` 和 `KB_APPROVE=1` 是两个有记录在案的绕过方式，都会留下痕迹，也都归主人用。

**出击封锁**（不以主人的名义送出任何东西；先问）运行在同一个 `plug gate pretool` 钩子里，一份 Claude Code、Codex 和 Antigravity 共用的名单。它是常见对外写命令的绊线，不是沙箱：读放行（不带写方法的 curl/wget、WebFetch、读邮件），名单上的写形式拒绝（带写方法或上传参数的 curl/wget、PowerShell 的 -Method Post/-Body、Python 的 requests.post/httpx/smtplib、ssh/scp/sendmail、git push、gh、Artifact、MCP 的 send/reply/forward/submit/pay/publish），名单外的它看不见：任意代码的网络写入、浏览器点击（2026-09-07 审计 X-02）。一条规则可以带 `except`：整条命令从第一个字符到最后一个字符都匹配它，这条规则才让路（闸自己加首尾锚，前后带不了别的东西），每次这样放行在遥测里记成 `sortie_except`（D102）。决定是一个退出码为 0 的进程在 stdout 上打出的一行 JSON（Claude/Codex 用 `hookSpecificOutput.permissionDecision: "deny"`，Antigravity 用 `{"decision": "deny", "reason": …}`；D65、D88）。Codex 自己的 `approval_policy` 和 `sandbox_mode` 叠在上面当第二层；`plug check --contact codex` 会把两者都打出来。Antigravity 的 shell 工具（`run_command`、`send_command_input`、`manage_task(send_input)`）与 MCP 调用（`call_mcp_tool` / `mcp_*`）由 `src/pilots/mod.rs` 统一归一。此外 Claude Code 与 Codex 还有压缩固定项（`plug gate precompact`）和每会话一次的 Stop 钩子记录提醒（`plug gate stop`）。

## 为什么会有它

一个同类的、被广泛使用的工具，13,000 星，对每一个中文查询都悄无声息地什么都不返回，持续了三个半月。这就是为什么在这里中文召回为零是一个 ERROR，而不是警告，也是为什么 `plug eval` 一看到就以非零退出。

2026-09-02 的一次全面复查，找出八个缺陷，绿的测试套件和绿的验收脚本都放它们过去了。每一个都在封锁真正的强度上。出击封锁从没看见过 PowerShell 工具。pre-commit 在 git 默认的 `quotePath` 下读不出中文文件名，于是把那些文件悄悄地留在了没保护的状态。两个环境变量能改掉 pre-commit 检查的对象。每个修复都带着一个在旧代码上会失败的测试落地（D65 到 D72），每个都在第二天用两个驾驶员的实机会话重新验证过。

接着机器是被砍，不是被养大。开机面板离开了模型的上下文，去了主人的屏幕。pre-commit 被削到只做拒绝、别的都不做。索引学会了在读取时自己重建。记录提醒被改成一次会话只提醒一遍（D73 到 D79）。

2026-09-07 一次外部审计以只读的方式读了两个仓，找出两条绕过封锁的路。pre-commit 的保护策略取自工作区，于是一行没有提交的 `unprotected:` 就能替一次并不包含这行的提交解开保护路径。而出击封锁是一份命令拼法的名单：一个普通的 `requests.post(...)` 写在钩子确实匹配到的 Bash 调用里，它从来没看见。两条都在当天修掉，各配一个在旧代码上会失败的测试，测试从 127 个变成 134 个。审计自带的修复计划大半没有采纳：主键、迁移作业、交叉矩阵、签认流程，这些是给多人产品做的，而这是一个人自己用的工具。除了那两个洞，审计值钱的地方是措辞：这份 README 里有几处说法比代码更满，现在改成代码真正做到的样子。

有一次一个盲评委仅凭文件名就写出了一份完整、笃定的判定，因为它的读文件工具被拒了。有一条规则就是从这来的：一份判定必须引用两处你能在正文里找到的具体内容，否则作废（`docs/BENCH.md`）。

## 五分钟

```
git clone https://github.com/Blacksun10282022/entryplug.git && cd entryplug
cargo build --release       # 产出单文件 target/release/plug(.exe)，约 3 MB，零运行时依赖
plug --root example-tool index --full
plug --root example-tool status
plug --root example-tool search 诡道
plug --root example-tool check
plug --root example-tool eval bench/public/goldset-sunzi.yaml
cargo test --offline        # C0-C4 验收、v2 门禁/并发/Diff、LOC 与防泄露棘轮测试
```

`plug search` 默认覆盖字典、打法和记录；语料要加 `--scope corpus`（MCP 上是 `scope=corpus`）。没有命中时，末行是 `showing 0/0`；没有索引时它会明说，并以 1 退出。

上面跑的是示例上的机器。要让它从你自己的判断出发工作，就造你自己的素体（下一节）。集成模板在 `pilots/claude-code/`、`pilots/codex/` 和 `pilots/antigravity/`，原生闸门在 `src/gates/mod.rs`，形状在 `docs/SHAPES.md`，一路上做过的每个决定在 `docs/DECISIONS.md`。

## 造你自己的素体

entryplug 是机器：克隆一次就好，你自己的东西不要放进去。你的素体是另一个属于你自己的 git 仓，结构照 `example-tool/`。**在那个仓里工作**：Claude Code、Codex 或 Antigravity 要在那里打开，不要在 `entryplug/` 里打开，因为 deny 规则只约束项目根就是内容仓的会话，而 Antigravity 只会从它启动的位置往上找插件。

```
mkdir my-unit && cd my-unit && git init
cp <entryplug>/example-tool/plug.yaml .     # 然后把 tools: 改成 []、设好 language:，outbound: 那段保留
mkdir -p self/facts self/records proposals/pending
# 写好 self/RULES.md、self/style.md 和 self/facts/ 里的一个文件（见下），然后：
git add -A && git commit -m "Base: first rules"
plug init --pilot claude-code               # 或 codex、antigravity、both（前两个）、all：装上两道封锁
git add -A && git commit -m "plug init"
plug index && plug status                   # 面板最后一行应是 SYNC RATE 100.0%
plug check --contact claude-code            # 四步全 OK
claude                                      # 或 codex，或在这个文件夹上开 agy / Antigravity app；永远从这里启动
```

顺序要紧。`plug.yaml` 定好、第一批规则写好，都要在 `plug init` **之前**。装上之后，`self/RULES.md`、`self/facts/`、`plug.yaml` 和登记在里面的每件装备就锁上了：驾驶员改不了，碰到它们的提交会被拒。从那以后，改动就是驾驶员写进 `proposals/pending/` 的改装申请，由你用 `plug apply` 批准（见[主人的两行命令](#主人的两行命令)）。复制来的 `outbound:` 那段要留着：没有它，出击封锁就没有东西可拦。

### 里面放什么

- **`self/RULES.md`**：五到十个你反复要做的决定。分两层比较好用，跟示例一样：底线（撞上就停，驾驶员指出冲突，不能不同意）和判断规则（驾驶员可以不同意，但要说出是哪条、为什么，最后你定）。一行一条：`- J1 · 陈述 [YYYY-MM · 来源]`。文件开头是 `model: … reviewed: YYYY-MM-DD`，结尾是一个 `## 已退役` 段，规则退役时挪到这里，不删。机器按原样读三个标记：`复核 YYYY-MM`（到期复核）、段标题里的 `到期 YYYY-MM-DD`（整段作废）、段标题里的 `退役`（已退役）；英文素体对应写 `review by YYYY-MM`、`expires YYYY-MM-DD`、`## Retired`。完整格式在 `docs/SHAPES.md`。
- **`self/facts/`**：关于你处境的、能核实的事（日期、数字、约束），每条带来源。不放看法。
- **`self/style.md`**：回答该是什么样：语言、长短、哪些不要。
- **`self/records/`**：先空着。飞行记录由驾驶员在你干活时写，新规则从这里长出来。
- **`tools/`**：第一天不要造装备。同一类问题反复出现了，再照 `example-tool/tools/sunzi/` 的样子在 `workshop/` 里造一件，然后用改装申请登记。

### 让驾驶员帮你搭

多数人会让驾驶员来动手。在新建的空文件夹里做，在 `plug init` 之前做，规则要是你自己的：

```
在这个文件夹里搭一个 entryplug 内容仓，以 <entryplug>/docs/SHAPES.md 和 <entryplug>/example-tool/
为参照。从示例复制 plug.yaml，把 tools 设成 []、language 设成中文，outbound 那段保留。建
self/RULES.md，只要文件头和两层、不要规则，再建 self/style.md、self/facts/、self/records/。然后一次
问我一个问题，问我反复要做的决定，把我的回答用我的原话写成规则。不要自己编规则。提交前先给我看
RULES.md。不要跑 plug init。
```

模型自己写出来的素体装的是模型的判断，不是你的；封锁只保护你放进去的东西。

### 机器变了之后，更新一个已装好的仓

`plug init` 是幂等的，但它只在地图（`CLAUDE.md` / `AGENTS.md` / `GEMINI.md`）缺失时才写，因为它们是留着装好之后给人改的。值得知道的后果：这里改正了一个模板，早先装好的仓仍留着旧文字。生成的文件（钩子、deny 规则、`.mcp.json`、说明书镜像）会因重跑 `plug init` 而刷新；地图不会。所以升级机器之后，按你用的驾驶员重跑 `plug init`（三个都用就是 `--pilot all`），再把你的地图和 `pilots/claude-code/CLAUDE.md`、`pilots/codex/AGENTS.md`、`pilots/antigravity/GEMINI.md` 做 diff，把变了的部分抄过去。`plug check` 会机械地抓出那一条会误导驾驶员认识自己边界的过期说法（代码 `map_claim`）；其余的都靠 diff。

## 会话续接和复盘覆盖范围

确认新建记录后，程序把该版本关联到当前对话。补写其他旧记录不会改变关联。Codex 和 Claude Code 在压缩后再次核对。Antigravity 每次调用前按当前对话标识核对，同一父对话下的不同会话各自独立。只有单轮标识、记录不存在或版本变化时，沿用客户端摘要及当前请求。旧共享文件不参与续接，之前的授权不会随交接转移。

在接手窗口说「接手 Codex 的兰花步道项目」，也可以省略来源，说「接手兰花步道」。程序会在现有记录中按作者、主题或文件名里的完整词组核对。只有一条符合条件且未被取代时，直接关联到当前会话。遇到别称或多个分支，接手窗口会结合记录和流水核对，仍有歧义时简短问一次。确认后由接手窗口完成关联。程序会再次检查路径、来源和候选版本。说「取消接手」即可解除。

也可以单独发 `@pin self/records/<文件名>.md` 或 `@pin clear`。交接的记录优先于新建记录。普通新建记录要经过同一次写入前后的配对事件才会自动关联。连续 30 天不用的关联会过期。

`plug review --since 7d` 从七天前的本地零点开始统计。文字和 JSON 报告都会给出保留区间、已知缺口、损坏行和最近复盘时间。覆盖不完整时，计数仅代表实际读到的事件。当前日志沿用 `telemetry.jsonl`，同时读取旧版 `.1` 及按日归档的文件。跨日或写满 5 MiB 时分段，保留今天和前 30 个日期，合计上限 100 MiB。最近一次复盘完成时间另存于 `last-review.json`。只有 `--mark-reviewed` 会登记新的完成时间。

## 开机面板

`plug status` 是开机自检。它是一块由实测事实组成的面板：索引是真的被查询、被计时的。它从不是规则，也从不是搜索结果。

![boot panel](docs/boot-panel.svg)

上面这块面板是孙子示例装备出厂时、`plug init` 之前的样子。自检发现索引、素体、工作区和装备舱是健康的（`[OK]`），封锁还没装（`[NG]`），并写明了该跑什么（`plug init --pilot all`）。面板报告的是它真正查到的东西：在内容仓里 `plug init` 会装上暴走封锁，出击封锁则在每个驾驶员信任了钩子之后各自变绿。在这些封锁装好之前报橙色，正是自检在起作用。

`plug init` 会把这块面板接到 SessionStart。手动接就是：

```json
{ "hooks": { "SessionStart": [ { "matcher": "startup|resume|clear",
  "hooks": [ { "type": "command",
    "command": "\"<path-to-plug>\" --root \"<content-repo>\" status --emit", "timeout": 30 } ] } ] } }
```

`--emit` 把面板显示在主人的屏幕上（`systemMessage`），只把一行判定作为 `additionalContext` 递给驾驶员（D74）。`AGENTS.md` 则叫 Codex 式的驾驶员一上来先跑 `plug status`。Antigravity 的 SessionStart 有它自己的格式，所以它的插件调用 `status --emit antigravity`：判定那一行作为注入的系统消息交给驾驶员；面板放在这条消息的 `renderInfo.markdown` 里，但 App 和 `agy` 都不显示（它们的界面不显示注入的系统消息），所以在这一侧主人想看面板就自己跑 `plug status`（D89）。

记录可以带 `due: YYYY-MM-DD`，写明这条判断哪天结算。从那天起，面板多出一行 `[--] Records due`，报最早到期的那条和另有几条；这一行也随判定一起递给驾驶员，直到 `outcome` 填上。它是主人的待办，不是哪一层坏了：不计入同步率，也从不让判定变橙（D86）。

## 插上插栓和不插的区别

下面是一对：同一个处境，在孙子示例装备上、用同一个模型（gpt-6-astra）答了两遍，一遍带装备，一遍是裸模型。没有附任何分数。自己读这两份，看差别。

> 一个合作方谈了两个月，每次都说「再等等，下周给答复」，但每次会面又主动加新条件。我这边预算月底到期。要不要现在给最后期限？

*链接目标已缩短为仓内路径，其余一字未改。*

<details>
<summary>A. 带装备（孙子装备）</summary>

**要，现在就设定本轮合作的截止日。日期从预算月底到期往前倒排，留足你方审批、签约或下单的时间；到点拿不到必要确认，就停止为这一轮继续等待。** 前提是，这个后果你确实会执行。

[my reading] 我读这个局面，最关键的是：**答复不断往后移，条件却不断往前加。** 对方每次会面都有机会增加要求，你却越来越接近预算到期。即使你还没有接受任何新增条件，继续这样谈，也会压缩你审核条件和决定退出的时间。

用 sunzi 的几个概念拆开看：

- **形：先看你能守住什么。** 目前确定的是你的预算有期限；你有没有替代方案、能否延期、接受不了哪些条件，还不清楚。先把最晚确认日和可接受条件定下来，才能知道自己能等到哪里。《形》引用的“不可胜在己，可胜在敌”，落在这里，就是先安排好自己能控制的部分。[《形》·观察 ^p0012](example-tool/tools/sunzi/dict/xing.md)
- **势：[my reading] 时间正在增加你这边的压力。** 对方等一天付出多少，我们不知道；但你的剩余办理时间确实在减少。已经谈了两个月，也容易让你为了不白谈而接受最后一轮条件。
- **虚实：[my reading] 现在谈判的节奏主要跟着对方走。** “下周答复”和“再加一项”不断改变你接下来要处理的事。设截止日，是把你方资源安排重新放进谈判。《虚实》以“致人而不致于人”观察这种主动权关系。[《虚实》·观察 ^p0021](example-tool/tools/sunzi/dict/xu-shi.md)

目录匹配是 **partial（部分命中）**：[《对方在谈判里拖延》](example-tool/tools/sunzi/playbooks/opponent-delays.md) 的“信号／反模式／退出条件”覆盖反复改期和新增条件；但你没有说自己准备让步，也没有交代对方是否已经给过书面时间表，不能把整个打法照套。

**最强反证是：对方可能真的卡在内部审批。** 联系人可能没有拍板权，新条件可能来自不同审批人的陆续反馈。期限过短，可能让本来能成的合作提前结束。因此，我还看不清他们是否故意拖延，也不能判断给期限能否促成成交；现有信息足够支持你限制等待时间。

**会让我改判的，是可核实的推进证据：** 谁最终拍板、还有哪些审批事项、完整条件是什么、何时完成，并由实际负责人确认。如果这些节点能赶上你的预算窗口，可以按节点继续等。“下周应该可以”本身还不够。如果你的预算实际上可以延期，也应重新计算期限。

今天先做一件事：**确认你方使用这笔预算必须完成哪些手续、需要几天，从月底倒推出最晚确认日。** 同时想清楚，到那一天仍没确认，你是否接受本轮不成。没有这个准备，最后期限很容易又变成一次延期。

日期核定后，你可以这样说：

> 为安排本轮合作，请在［日期］前确认完整条件及［本轮所需文件］；如仍有审批未完成，请一并列明剩余事项、负责人和完成时间。这个日期之后，我们无法继续按本轮预算安排；后续合作需重新确认预算和条件。

新增条件可以评估，但每次增加条件，都应重新核算成本和所需时间，不能默认再换来一周。

你有两个具体选项：

- **A｜现在明确本轮截止日。** 适合预算期限确定、你也准备到点停止等待的情况。要求此前交齐必要确认，逾期结束这一轮预算安排，保留以后重谈的余地。
- **B｜先给一次短的核实窗口。** 例如两个工作日，且不能超过你方最晚确认日。让对方说明拍板人、剩余审批和书面时间表；能落实就按节点等，仍只有“下周”就执行本轮截止。

[what I did not look up] 未核查对方真实审批链、最近五次原始往来、双方替代方案及预算文件；未打开语料原文或外部行情材料。

你选什么？（一句话 / A / B；不想说就跳过）

</details>

<details>
<summary>B. 不插插栓（裸模型）</summary>

**建议现在给出明确期限，并把它定义为“本轮预算和方案的有效期”。** 你有真实的时间约束，继续开放式等待，会让预算风险全部落在你这边。

值得警惕的是：对方一边推迟答复，一边增加条件，说明谈判还没有真正收口。原因可能是内部无法拍板、合作优先级低，也可能是在持续争取更好的条件。现在不必猜透动机，关键是检验对方能否作出具体承诺。主动见面说明有兴趣，不能等同于准备成交。

可以按三个步骤推进：

1. **先确定你自己的最晚成交日。** 从月底倒推内部审批、法务、签约等必要时间，留出余量。期限不能设在预算到期当天。
2. **要求一次性列清剩余条件和决策流程。** 明确还差什么、谁能拍板、何时完成。继续新增实质条件，就需要重新评估价格、交期和可行性。
3. **说明到期后的实际处理。** 未能按期完成，就结束本轮预算安排；以后再谈，按届时预算和条件重新评估。只给你确实会执行的后果。

可以这样说：

> 我们希望促成合作，也需要配合月底的预算截止时间。按内部流程倒推，需要在×月×日前确认全部商务条件，并在×月×日前完成必要审批和签约。请贵方在第一个日期前汇总所有剩余条件，并确认最终决策人和审批时间表。若无法按期完成，本轮预算将无法继续为该项目保留，后续合作需要按届时情况重新评估。

对方若再说“下周”，就看有没有**明确的待办事项、负责人和完成日期**。有这些，可以判断是否值得在预算允许范围内调整；只有口头保证、同时继续加条件，就应按期限退出本轮。

已经谈了两个月，是判断对方推进能力的证据，不是继续让步的理由。期限的价值，是让你及时知道这笔合作能否落地，并保留自己的选择空间。

</details>

## 怎么衡量

三样东西，三种方法，从不并成一个数。

| 指标 | 结果 | 复现 | 截至 |
|---|---|---|---|
| C0–C4 验收、v2 门禁/并发、英文示例与架构棘轮 | 25/25 条 Rust 测试全通过，0 警告 | `cargo test --offline` | 2026-12-18 |
| 单文件体积 / 生产代码行数 | 3.15 MiB（`<=4.0 MB`）· 3,700 行（`<=3,700`） | `cargo build --release --offline` | 2026-12-18 |
| 黄金集 recall@10 | 0.98（中文 0.96，英文 1.00），n=50 | `plug --root example-tool eval bench/public/goldset-sunzi.yaml` | 2026-12-05 |

`tests/integration.rs` 将公开黄金集召回率压在 0.96 下限并断言中文召回永不为零，另把英文示例 `example-en/` 原样跑一遍，再在副本里按英文章节名和标记逐个弄坏一次；`tests/ratchets_and_noleak.rs` 限制原模块合计不超过 3,400 行，计入会话续接、日志归档及两者共用的原子写入后总计不超过 3,700 行，并检查禁用符号与公仓防泄露规则，并守住英文 README 与 `example-en/` 零汉字。

私有盲测跑在主人自己的处境上，那些处境从不进这个仓；只有一个登记过的用例文件哈希、以及随后的一个比例连同它的区间可以公布（`bench/registry.md`）。下面这些行，是盲选在全部六个处境都选了带装备那份的行：

| 装备 | 驾驶员 | 评委 | 盲选 | 95% 区间 |
|---|---|---|---|---|
| A，一份阅读说明书 | Fable 5.1 | Fable 5.1 | 6/6 | 0.61 到 1.00 |
| A | Opus 5 | Fable 5.1 | 6/6 | 0.61 到 1.00 |
| A | GPT-5.6 | Fable 5.1 | 6/6 | 0.61 到 1.00 |
| A | GPT-6-astra | Fable 5.1 | 6/6 | 0.61 到 1.00 |
| B，一份筛选说明书 | Fable 5.1 | Fable 5.1 | 6/6 | 0.61 到 1.00 |
| B | GPT-6-astra | Fable 5.1 | 6/6 | 0.61 到 1.00 |
| B | Opus 5 | GPT-5.6 | 6/6 | 0.61 到 1.00 |
| B | GPT-5.6 | GPT-6-astra（读主人所引材料）| 6/6 | 0.61 到 1.00 |

那个 `6/6` 要按它数的东西读：一个指名的评委在一轮里选中带装备的对子数，六个处境由说明书作者本人挑选、并在各版之间反复使用。在那个会去读主人所引材料的更严评委下，说明书 A 的最新版在三个驾驶员上过线、在第四个上没过；而每一行标着 2026-09-05 的登记，都是跑完之后补写的，不是跑之前登记的。这两点写在 `bench/registry.md` 里，通过线写在 `docs/BENCH.md` 里。

其余每一行，包括那个会去读主人所引材料、并把自己打不开的事实扣分的评委，都在 `bench/registry.md` 里。这里不公布任何 LLM 评委给出的质量分：离开这个仓的，只是一个登记过的比例连同它的区间，从不是评委的某个数，也从不是一个总分。按每份回答计量，带装备那份的成本是裸模型的 3 到 17 倍；逐例成本表留在内容仓的 workshop 里。

## 主人的两行命令

驾驶员可以写一条改装申请；只有主人能批准。每个提案文件末尾都带着同一段，驾驶员会把它贴进回复里：

```
in a terminal:  plug apply proposals/pending/<file>.md
                plug apply proposals/pending/<file>.md --reject "reason"
from the chat:  ! plug apply proposals/pending/<file>.md --owner
                ! plug apply proposals/pending/<file>.md --reject "reason" --owner
look first (anyone, anywhere):  plug apply proposals/pending/<file>.md --dry-run
```

为什么两种形式：在 Claude Code 或 Codex 里，`!` 前缀会在主人自己的会话里跑这条命令，但那个会话就是驾驶员运行的同一个环境，所以 `plug apply` 分不清一次主人的敲键和一次 agent 的工具调用，于是撞上 agent 标记就拒绝。所以聊天里的那种形式带 `--owner`（`PLUG_OWNER=1` 也行）；在真正的终端里没有任何标记，也不需要任何 flag。`--dry-run` 对任何人、任何地方都开放。一个驾驶员传 `--owner`，恰恰就是手动设 `KB_APPROVE` 那种被打破的承诺，而且和那一个一样，真正的兜底是 pre-commit。守门逻辑在 `src/cmd/apply.rs`。

## 两张卡片

### 在内容仓里，不插插栓

有些日子素体无关紧要，你就想要单纯的模型。要么在仓根放一个叫 **`.plug-off`** 的文件，要么直接说一声（“不用素体” 或 “leave the Base out of this one”）。

- 会关掉的：出击封锁、压缩固定项、Stop 钩子记录提醒，全部直接放行。不查素体，没有打法目录，不催记录。
- **不会**关掉的：暴走封锁（`PreToolUse` 工作区锁、deny 规则和 pre-commit）。不管插栓在不在，受保护的文件仍然受保护。`.plug-off` 不会让任何人能改 `self/RULES.md`。
- `plug status` 会报告它在不在，所以你永远不用猜自己在哪个模式。删掉这个文件就重新插上。

### 在内容仓之外，带着插栓

你想在完全另一个地方工作时用上某一件装备，另一个项目、或一个临时目录。

```
plug --root <content-repo> init --pilot claude-code --link-skills
```

那会把每个 `tools/*/SKILL.md` 复制进用户级的 skills 目录（`~/.claude/skills/<equipment>/`，Codex 是 `~/.agents/skills/<equipment>/`，Antigravity 是 `~/.gemini/config/skills/<equipment>/`；在 plug.yaml 里用 `pilots.<name>.user_skills` 覆盖），并把内容仓的绝对路径盖进去。这是一个手动触发，它不注册任何用户级 MCP 服务器：在内容仓之外，你拿到的是说明书，不是素体。

- 产物默认去 `<content-repo>/work/<equipment>/`。如果想在你工作的地方留一份，就写那份副本，并在里面记下主副本的路径。
- 素体在外面不加载，说明书也这么讲：装备会如实说明这一点，而不是去编主人的规则。
- 你不想让模型自己去够的装备，就在它 SKILL.md 的 frontmatter 里加 `disable-model-invocation: true`；这会一路带进用户级副本，也带进 Codex 的 `openai.yaml`；Antigravity 自己就读这一行（主人用 `/<equipment>` 叫它）。

## 布局

```
src/          main · config · util · domain/ (shapes · tokenize · entries · diff · quotes)
              · store/ (sqlite schema v2 · index · search · telemetry)
              · pilots/ (claude-code · codex · antigravity · trace) · gates/ · cmd/
pilots/       内嵌模板 CLAUDE.md · AGENTS.md · GEMINI.md · Codex openai.yaml
example-tool/ 孙子示例内容仓（语料公版，其余 CC0）；也是零依赖 CJK 二元切分 + 英文检索召回 0.98 的测试夹具
example-en/   纯英文示例内容仓：一位工程负责人的素体 + 装备 adr（CC0），英文版 README 的五分钟走的是它
tests/        integration.rs（C0-C4 与 v2 验收、英文示例逐别名验证）· ratchets_and_noleak.rs（代码红线、防泄露、英文面零汉字）
bench/        基准输入格式 · 公开迷你黄金集 · 私有盲测登记册
docs/         DECISIONS · SHAPES · BENCH
```

依赖：零运行时依赖——单个静态编译 Rust 二进制（`plug` / `plug.exe`，内置 SQLite 3 + FTS5）加 PATH 上的 `git`。源码构建需 Rust 工具链（`cargo build --release`）。

## 它不做什么

不训练模型，不用 LLM 给判断打分，不给总分；没有 agent 运行时、规则引擎或匹配器；入库时不做 LLM 抽取；没有定时任务，没有无人值守的 LLM 任务；没有插件市场，没有多用户，没有云同步，没有网页查看器。

## 许可与立场

机器是 MIT，示例内容是 CC0。**开源，但不接受贡献**（SQLite 的说法）：带复现步骤的 bug 报告欢迎，功能请求不欢迎，fork 随意，没有路线图。只有自动化验收测试完整通过时才打标签；最后一次验证在 `STATUS.md`。
