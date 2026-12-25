# 个人日报使用与恢复

当前源码专注个人日报。正式程序版本和任务回读见[当前状态](current-state.md)；停用流程的原操作说明见[历史记录](archive/history/daily-report-operations-through-20261031.md)。

## 生成与补充

`daily` 默认汇总上海时间上一个已结束自然日。每天 09:00 的任务扫描一次工作目录；错过触发时间由任务计划程序补执行。已发布日期再次触发时复用原报告，零模型调用。

```powershell
ai-daily-report.exe --config-dir <配置目录> daily --dry-run | Out-Host
ai-daily-report.exe --config-dir <配置目录> daily --target-date 2026-10-30 -i "补充说明" | Out-Host
ai-daily-report.exe --config-dir <配置目录> daily --target-date 2026-10-30 --no-save | Out-Host
ai-daily-report.exe --config-dir <配置目录> daily --target-date 2026-10-30 --regenerate --reason "补充材料后重新生成" | Out-Host
```

人工补充可通过 `-i` 或 `report.notes_dir/YYYY-MM-DD.md` 提供。两处补充去除重复段落后合计最多 2,000 字，文件材料最多 1,800,000 字，总输入最多 1,802,000 字。手工指定旧日期取得的是当前仍可见的文件内容，覆盖边界保留在报告中。

示例配置将单文件摘录设为 60,000 字、Excel 每表最多 500 条行记录、PDF 最多 50 页。Excel 仍为最多 5 个工作表和 20 列。旧配置中的 11 个 `scanner.summary_*` 字段继续按原值读写并参与配置指纹，个人日报的提取额度由 `excel_max_rows`、`pdf_max_pages`、`text_max_chars` 等字段控制。

程序内置的模型输出上限为 2,048 个词元（`llm.max_tokens`），单次请求上限为 160,000 个 UTF-8 字节（`llm.max_request_utf8_bytes`）。示例针对大材料分别提高到 8,192 个词元和 1,600,000 字节。实际请求还受已确认的模型容量约束。正文与依据附件合计最多 10,000,000 个 UTF-8 字节。正式运行的参数和验收记录见[当前状态](current-state.md)。

扫描器默认按文件名忽略 `~$*`、`*.tmp`、`.env*`、`*.key` 和 `*.pem`。最终配置显式指定 `scanner.ignored_patterns` 时使用指定名单，空列表清除文件名忽略规则。多个设置文件默认追加列表。若基础文件已有名单，在覆盖文件中清空时，设置 `scanner.dynaconf_merge: false` 和 `ignored_patterns: []`，并重列需要保留的其他扫描设置。旧配置若省略该字段，程序会按新名单计算扫描快照标识。示例继承这五条规则，并通过 `allowed_extensions` 指定八种文件格式，通过 `excluded_dirs` 排除六类目录。

解析内容在分配最终摘录之前还受 `scanner.context_max_chars` 限制。扩大单文件提取时，示例配置同步将这一容量设为 5,000,000 字，避免文件因前置容量不足而未被解析。未指定时保留原来的 500,000 字；该参数参与扫描上下文身份校验，旧冻结输入和历史请求按原内容恢复。

## 选择公司网关、Magpie 或 OpenAI

在项目目录运行下面的命令。`company` 使用公司网关，`magpie` 使用本机 Magpie 的 BOCHU DeepSeek，`openai` 使用原有 OpenAI 兼容接口。手工命令和定时任务都读取生效配置。

```powershell
# 查看目标接口、模型及密钥是否已配置，零模型调用。
.\scripts\set_model_service.ps1 -Service openai

# 预览本机 DeepSeek 配置。第二条命令经授权后才运行，会使用虚构材料并可能计费。
.\scripts\set_model_service.ps1 -Service magpie
.\scripts\set_model_service.ps1 -Service magpie -Apply -CheckModel

# 首次使用 OpenAI：用虚构材料完成接口检查，然后切换。
.\scripts\set_model_service.ps1 -Service openai -Apply -CheckModel

# 切回已验证的公司网关，零模型调用。
.\scripts\set_model_service.ps1 -Service company -Apply
```

OpenAI 密钥使用项目根目录现有 `.env` 中的 `OPENAI_API_KEY`，或 `config-rust/.secrets.yaml` 的 `api.openai_api_key`。添加密钥时保留已有公司网关配置，密钥不进入 Git 或诊断输出。缺少密钥、接口验证失败或配置回读不一致时，切换不会生效。

在当前配置目录的 `model-services.json` 中保存各连接的模型、地址和代理参数。仓库示例为 `scripts/model-services.example.json`，发布包将其放在 `config/model-services.example.json`。切换器只更新 `settings.windows.yaml` 中的 `llm`、`proxy` 分组，并保留其余设置和原文件备份。该覆盖文件使用 JSON 文本，程序按 YAML 兼容格式读取。已有非 JSON 的覆盖文件需要先保留原件并转换格式。项目 `.env` 或进程中的 `DAILY_REPORT_LLM__*`、`DAILY_REPORT_PROXY__*` 具有更高优先级，应避免同时配置同一项。

使用 `magpie` 时，`llm.local_magpie` 必须为 `true`，服务地址限定为 `http://127.0.0.1:3425/v1`，示例模型为 `bochu/deepseek-flash`。Magpie 管理上游认证。程序不向它转发服务商密钥，也不经其他代理。工作材料仍会由 Magpie 路由到上游模型。

新定时日报扫描前会读取 `/v1/models`，检查模型 ID 和 `/v1/chat/completions` 支持情况。若服务不可用、列表无效或模型缺失，程序会记录错误并停止，不会自动切换网关。请确保 Magpie 在运行时已启动。模型列表检查不代表上游可用，安装前仍需通过虚构样例自检。

Magpie 示例将单次模型输出上限设为 393,216 Token。按 1,000,000 Token 上下文及 1,024 的安全预留计算，程序的保守请求容量最多为 605,760 个 UTF-8 字节，仍受配置的请求字节数限制。模型输出额度和发布正文长度分别校验。旧的冻结输入未记录正文额度时继续按原上限 1,500 字渲染并预留附件空间。

`doctor --strict` 与 `daily --dry-run` 保持离线。

当前 OpenAI 连接地址为 `http://127.0.0.1:3425/v1`，模型为 Magpie 提供的 `openai/gpt-6.1-terra`，使用 `reasoning_effort: none` 和 `max_completion_tokens`。公司网关保持原有 DeepSeek 请求参数。模型参数依据 [GPT-6 官方说明](https://developers.openai.com/api/docs/guides/latest-model)与 [Chat Completions 参数说明](https://developers.openai.com/api/reference/resources/chat/subresources/completions/methods/create)，具体路由以 Magpie 的模型列表和接口实测为准。旧冻结请求继续按保存时的格式校验和恢复。

公司网关需要公司网络或 VPN；本机 OpenAI 入口需要 Magpie 持续运行并监听 3425 端口，程序直接访问本机接口。使用 OpenAI 官方服务时，可在连接配置中改为 `https://api.openai.com/v1`、官方模型名称及对应密钥。连接可单独设置 `proxy.https_proxy`，只作用于该程序。选择一项连接后，请求只发送给所选服务。

## 短正文与完整依据

新日报正文最多 20,000 个 Unicode 字符，计入正文内的标点、换行和引用。初稿超限时才进入单独记账的精简步骤。无法形成有效正文时，保留原发布和冻结记录。

附件保留每个采纳材料块的原文和位置，标明未覆盖范围。正文和附件按实际 UTF-8 字节合计最多 10,000,000 字节。数据库先保存可恢复的内容和哈希，再依次发布附件、正文，最后更新当前报告指针。

新生成使用 v7 冻结输入和 v8 模型计划，发布记录沿用旧程序可读的 v6 格式。历史冻结输入按其原版本回放。

## 故障恢复与历史查询

```powershell
ai-daily-report.exe --config-dir <配置目录> runs --target-date 2026-10-30 | Out-Host
ai-daily-report.exe --config-dir <配置目录> repair-output --target-date 2026-10-30 | Out-Host
ai-daily-report.exe --config-dir <配置目录> repair-output --run-id <运行编号> | Out-Host
ai-daily-report.exe --config-dir <配置目录> search --query "预算 审批" --kind all | Out-Host
```

检索输入以空格分隔的关键词时，按相关性列出全部词均出现的片段。需要匹配原有词序和空格时使用 `search --query "预算 审批" --phrase`。依据附件的命中提供已保存附件的定位信息。

目标日期与运行编号只能选择一项。运行编号可定位旧日报、周报或月报。输出恢复读取数据库原文及附件，零扫描、零模型调用；检测到人工编辑时保留文件并报告冲突。

2026-11-22 验收基线另有 18 个历史发布文件只保有原件，包括早期周报和月报。使用本机验收目录 `.artifacts/kernel-v2-20261122/historical-originals` 中的离线工具恢复。从主仓库目录执行以下命令，`$destination` 指向一个全新的目录。工具核对原件包指纹和每个文件的字节，可在独立目录查看恢复结果。

```powershell
$vault = '.artifacts/kernel-v2-20261122/historical-originals'
$sha = (Get-Content -Raw "$vault/receipt.json" | ConvertFrom-Json).sha256
& ./.venv/Scripts/python.exe "$vault/restore_offline.py" --catalog "$vault/published-originals.sqlite3" --sha256 $sha --output $destination
```

个人日报执行中断后，重新运行该日期会读取冻结输入、验证请求和响应身份，复用已有成功响应，仅执行尚未完成的个人步骤。源文件后续变化不会改变该冻结输入。处理材料过期后，已保存的发布正文及附件仍可恢复。

跨包续跑使用原运行配置，包括旧版显式扫描设置和补充材料的有效目录。`report.notes_dir` 的相对路径从程序目录解析。切换程序目录时，使用指向原有效目录的绝对路径可维持同一配置指纹。发送冻结材料时仍复核当前来源权限。已发布文件缺失时，`repair-output` 直接恢复库中保存的字节。

新程序保留旧通用日报与周月报的历史记录；这些旧生成任务的续跑使用原版本及配套配置。旧 `evidence` 配置可以查询和恢复历史，用于生成时会明确提示功能退役。新配置默认使用个人日报。

## 预算与巡检

程序总预算 300 秒，270 秒后停止启动新工作。扫描最多 120 秒，默认并发为可用处理器数与 4 的较小值，显式 `scanner.max_workers` 继续生效。每个模型步骤仍有有限尝试和请求超时，通信失败后停止本轮请求。未知结果继续保留在调用账本中。预览、失败和重试均留有记录；累计调用次数、token 与金额不作为调用阻断额度。

个人日报在启动和运行时分别申请报告锁，每次的等待上限取 `recovery.lock_wait_seconds`、5 秒和 270 秒工作预算剩余时间中的最小值（设为 `0` 秒时立即尝试一次），处理锁和历史修复各有独立的等待规则。

通用运行快照由 `retention.snapshot_max_mib` 限制，示例继承内置的 512 MiB。个人日报在 `data_dir/daily_cache` 单独计算处理文件和空间预留，合计最多 1 GiB，正文材料最长保留 7 天。诊断细节保留 30 天、最多 8 MiB，个人运行日志保留 30 天、最多 2 MiB。历史异常在材料过期后仍可见，并在当前发布解决问题后解除。

`health` 检查 Daily/Health 两项任务上下文、报告与附件哈希、运行与历史异常、扫描索引、磁盘和数据库完整性；零模型调用。退出码 0/1/2 分别表示健康、预警、不健康。正式健康任务每天 11:00、23:00 执行，启用 `StartWhenAvailable`，错过计划时间后在任务可运行时补执行。

未指定目标日期时，健康检查与日报任务使用相同的上海时间计划：09:00 前检查前天，09:00 起检查昨天。缺失报告在计划触发时间加 300 秒运行预算内显示尚未到期；实际补跑仍在预算内时显示正在生成。超过预算仍未发布继续报错。已发布文件仍立即校验，历史失败、损坏文件和过期未完成运行继续告警。

## 纯图 PDF 的本地文字识别

候选包支持在个人扫描配置中显式启用离线 OCR，即从页面图像识别文字。程序核实整份文档的每一页都含图像且均无文字层后，才可选入。正常文字、混合页、空白页、受保护或未完整检查的文档保留各自的解析结果与范围说明。

```yaml
scanner:
  pdf_image_ocr:
    enabled: true
    max_files: 1
    max_pages: 3
```

上述文件数和页数是一次扫描的总额度。每份文件最多识别 3 页、8,192 字符、15 秒，并受剩余扫描时间限制。识别结果带有原页码和待核实标记。金额、表格和否定条件应与该页原件核对。默认设置关闭识字。旧 `ocr` 命令以及周月报生成、批量补跑和覆盖修复作业保持退役。
