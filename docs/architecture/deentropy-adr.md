# 架构降熵决策记录（ADR）与待确认事项

## 2026-12-13　性能与边界

### ADR-088　行号、公式、合计与缺行标记随表格行移动

采样行转换为展示行时直接保留元数据。渲染按缺行标记划分连续区段，避免维护另一个行号数组和两套集合。合计优先、缺行后重新确认表头和实际列号的行为保持不变。

### ADR-087　解析与摘录原子追加同一组证据

解析器与摘录分配器复用 `ParsedContentAudit::try_append_units`。同时计入换行、字符、单元、序列化元数据和来源范围，任何一项超限时撤销整组内容并保持原计量。使用 `SourceRange` 自身的相等和哈希规则去重，保留第一次出现的顺序。

### ADR-086　空白表格记录不占用事实预算

CSV 在解析层把空记录和被后续相同表头取代的未使用标签标记为占位。二次分配字符预算时只在有有效数据的情况下保留必要表头和单位。原始行号和读取范围不随标记变化。

### ADR-085　重新生成只替代时间不晚于当前报告的尝试

重新生成确认发布时，使用恢复流程共用的时间解析规则，把同一日期的未完成报告换算为实际时刻。只将不晚于替换版本的运行标成已替代。时间不可确认、后来启动的运行以及已捕获外部冲突的记录均保留。筛选和状态变更仍在发布事务中完成。

### ADR-084　复核根目录内的实际文件位置

首次建立版本保护、读取缓存和计算文件摘要时，用发现阶段的实际路径身份核对当前路径。即使文件仍在工作目录内、大小与修改时间完全相同，目录联接也不能把已排除的另一个文件带入这次扫描。保留每次的真实路径检查、已打开句柄的身份验证与内容哈希回退。

### ADR-083　扫描快照的写入与回放共用记录规则

把候选文件展开为按原顺序生成的快照行。任一行无法保存则拒绝建快照，回放也按同一规则拒绝。检验逐行进行，路径允许从清单字节借用，不再构造另一份行集合。预算与重填轮次单独核对，引用顺序与记录指纹仍由缓存验证。保留 v4 元组和老版本来源前缀。

### ADR-082　发布确认只复用刚核验的同一条报告记录

写入来源时复用同一条预编译语句，校验报告时直接从借用的内容构造类型。已有完整附件的个人日报复用已校验的版本与报告类型。最终写事务重新读取运行，逐字段核对正文、报告 JSON、版本指针和其他状态，任何变化都会阻止确认。旧版公开确认接口仍从库存内容自行读取版本和类型。

### ADR-081　恢复告警跨重试和压缩保持同一条记录

同日没有可用发布时，只有开始执行、尚无正文和错误的重试不能替代上次失败。摘要压缩前后按绝对时间和运行编号确定最近一次失败，保留历史日期行缺失时的已发布报告。按日期批量选编号，再逐条处理入选正文。压缩前验证摘要中的计数、时间和对应记录，保留未知历史字段。记录未返回用量时仍计入固定的 1,024 字节诊断开销。

自动维护提交遇到明确的数据库忙错误时，只有事务确实回滚才允许让步。显式维护、其他失败以及正式发布仍报告各自的错误。没有将线上既有故障归因于这组模拟实验。

### ADR-080　按工作目录以下的父目录匹配排除名称

遍历和归档权限核对均只对工作目录下的目录名应用名称排除。保留单条目录名称与带分隔符的明确路径之间的差别，继续按规范化真实位置验证明确排除路径。文件名通配符独立匹配。

### ADR-079　根目录和候选文件分别确认

用发现阶段已经确认的真实根目录约束本次调度。首次读取、计算内容指纹和每次缓存复用仍核对当前文件的实际位置、可访问状态与版本。如果父目录被改为指向其他位置的链接，文件必须仍在原范围内才可以继续。普通文本任务跳过空闲 PDF 客户端的重复加锁。保留原有一次性发现和文件检查接口。

### ADR-078　个人日报在同一事务登记运行和扫描阶段

新扫描在一次事务中保存运行编号、扫描状态和个人标记，提交后立即进入文件发现。旧版公开创建接口仍返回初始状态，并在当前连接读回运行。手工恢复和调度激活边界保持不变，不合并材料冻结、模型预留或发布确认。

### ADR-077　Windows 文件时间使用已锁定的系统类型

通过工作区已锁定的 `windows-sys` 使用 `FILE_STAT_INFORMATION` 和函数加载声明，移除重复的字段布局与导入声明。继续在运行时识别文件时间查询能力，保留旧 Windows 以及重定向、不可用云文件的既有处理。没有新增依赖包。

### ADR-076　扫描缓存的查询截止时间交给数据库连接

启用已锁定的 `rusqlite` 的 `hooks` 功能。连接直接持有截止时间，每 4,096 条虚拟机指令检查一次，无需应用另行管理回调指针和连接包装。保留写锁等待的独立上限。完整性检查单条指令可能耗时较长，健康检查仍按 50 毫秒独立探测报告锁。

### ADR-075　表格异常行与共享文字保留真实位置

工作表只读取表体内的正常元素，共享字符串和内联文字只接受表格命名空间中直接显示的文字与富文本段。拼音、扩展节点和重复坐标不得替代业务原文。出现坏行时终止旧表头和单位继承，按真实列号保留后续有效数字。冲突的工作表映射保持不可用。

采样同时核算字符、内容单元和范围上限。优先保留直接证据、必要的表头与单位，再用剩余额度补充统计。宽表首列异常、尾部合计和 XML 纯文字标记均有独立样例。文档和幻灯片复用压缩包目录检索，保持各自路径规则。

### ADR-074　缓存复用与首次扫描共用授权和 PDF 结算

首次扫描、单文件缓存和批量快照复用同一调度预算。Windows 缓存读取时需要正文读取权，并以非阻塞共享锁验证字节范围可读性。不满足条件的命中不延长保留期。确定未派发时退回 PDF 页数，派发结果不明时保留扣费。快照校验失败先还原当次预算，再按原顺序实际扫描。

Office 候选在同一次扫描中复用允许扩展名和忽略模式，原后缀和实测格式分别校验。发送和发布时重新读取有效配置，比较规范化的目录层级，保留原文件身份、版本、实际解析器和执行通道。

### ADR-073　共用排除规则，文本窗口只保留能确定语义的记录

目录遍历按真实路径识别排除目录。历史路径复核复用已编译的通配符和目录名单，每次仍按当前文件系统判定。Windows 路径按相同大小写与父级规则比较。过滤器独立拥有规则，原单次接口沿用相同实现。

日志尾部读取丢弃被切断的首行，避免去掉否定词后改变含义。CSV 选行同时计入表头、单位和正文，空记录不能解除金额的单位依赖。复用字符位置和条件判断，保留实际读取范围。

### ADR-072　冻结 JSON 在能确认原字节语义时一次解码

没有特殊键风险的整数、字符串和容器可直接使用标准 JSON 值。存在浮点数时，必须能按原字节重新编码才使用该路径。含保留键、低位转义字符、大整数和特殊数值表示的输入仍由原始词元解码器恢复。保留 128 层限制及原有数字与键的转义规则。大日报筛选字段时仍验证未选字段的字符串编码。

### ADR-071　检索索引保持 v7，并标明大日报的提取规则

只在源库含至少 8 MiB 的日报时，修订标识携带提取规则。大日报的内容哈希同时标注规则，双向切换时按需更新。普通历史报告仍兼容旧程序的只读索引。写入前核对业务库与索引文件的身份和表名。登记、片段、全文索引记录数或必要对象不完整时重建派生索引。

检索在同一次遍历里计数并保留排序靠前的条目，最后按页生成摘要。窄日期筛选只在行号连续时省略重复日期校验。保留短词、原句、来源标签与并列结果的顺序。

### ADR-070　大表边界用例复用工作区的 ZIP 写入器

大表测试用现有版本的 `zip` 作为测试依赖，合并原工作簿并追加不压缩的 XML 部件。以空填充的包大小计算余量，流式写入空格。仍对实际文件字节数、临界值上下各一字节、缓存、模型替身和发布证据逐项断言。正式程序依赖不增加。

### ADR-069　历史告警的两种输入共用同一组判定

从数据库读取的 JSON 直接按字段反序列化，类型不符仍会终止核验。公开的内存查询只提取可识别的字段和告警，单个无效字段不影响其他结果。移除泛型容错解码与外层包装，同时保留旧数组和缺少可选字段时的原有规则。

### ADR-068　诊断压缩只读取一遍正式发布编号

每次诊断维护使用独立 SQLite 连接，在临时表保存非空的正式运行编号。大小计量、候选分页和当前版本判断复用这份集合。写入前先获得立即事务，再核对主库的 `data_version`。其他连接已经提交变化或到达时限时终止本次维护。临时表随连接关闭释放，不改变正式数据库结构。

同一运行的过期引用与诊断压缩在一个事务内完成。历史摘要不是对象或计数类型异常时回滚并保留记录。运行次数、失败次数和耗时达到整数上界后不再增长，避免归零。

### ADR-067　中断恢复使用真实运行编号，只接续唯一已安装的替换正文

新旧日报同时存在时，先按日期、旧版本、旧哈希和安装位置筛选待发布记录。磁盘正文与唯一候选匹配才允许自动切换。发布前复查权限与正文，附件被修改时保留原文件，缺失时按库存字节补齐。确认发布前再次检查正文哈希。权限被收回或记录损坏时标为失败，保留可恢复阶段、当前版本和已捕获的文件冲突。

锁内选择实际恢复编号。失败日志读取同一运行阶段，成功时保留原有 `model_calls`，新增 `new_model_calls` 表示此次执行新登记的调用条数，复用历史响应时为零。账本中的预留也计入登记，传输结果仍以原始记录为准。按日期恢复使用现有业务索引，发布与修复复用已核验记录。

### ADR-066　公开读取与新增材料分别校验

公开的 `Selection::validate` 继续接受历史总量限制内的输入。新扫描与发起新模型计划均调用 `validate_admission` 独立核对文件和补充预算。自定义模板可能按遗漏条数生成锚点，先验证材料，再尝试排版。只有已冻结计划拥有合法匹配链接时，才能采用旧排版。

### ADR-065　同日失败按发布时间核对，检查让步只用一个完成信号

健康检查按范围、日期和是否要查全部历史发布缓存时间。判断待恢复运行时使用当前发布的创建时间，判断最近 24 小时的失败时使用最近一次有效成功的结束时间，保留同一时刻不算更晚成功的规则。失败明细仍按原行号排列并限制五条。诊断压缩后保留的告警用日期集合去重。

数据库完整性检查使用有作用域的线程和单个通道。检查完成即关闭通道。持有日报锁时让步，执行中每 50 毫秒检查一次，只有检查线程主动中断查询才可将数据库中断标为延期。

### ADR-064　以冻结链接识别历史附件，按完整事项核算正文

新扫描和新请求分别限制文件 180,000 字与补充 2,000 字。历史材料读取保留原总量验证。选材按整块计量并借用原始内容。新附件只合并列范围相同的未覆盖行。恢复已有计划时，只有既有附件链接和重新生成的完整哈希完全吻合才使用对应排版，冻结输入、计划和报告都沿用原字段。

默认模板每项自带分隔换行。精简失败后，同一个编译模板分别计算完整事项，优先保留所有下一步，按原优先级选取并恢复显示顺序，最后复核全文。最高优先级第一项单独就超限时，可以保留同级能放下的完整事项。自定义模板和旧版计划仍按各自的完整正文判断。

### ADR-063　维护任务逐条验证正文，运行列表只读取所选记录

清理与诊断压缩复用 `RunRecord` 校验结构。读取正文与报告数据时逐行检查类型和 UTF-8 编码，随即释放正文。遇到非法字段停止处理该批次。清理沿用完整保护关系，诊断压缩按创建时间和运行编号分批，使用现有索引筛选每批最多 128 条记录。列表先选定行号，再按原顺序读取展示字段。保留 v1 表结构、压缩事务和原始的时间排序。

### ADR-062　日报和健康任务共用有效存储位置

计划接口补充数据库目录、扫描库文件和日志目录。任务检查同时比较处理区与发布目录。旧版计划不提供新增位置时，要求配置目录一致；缺一个新字段或读取调度器失败时停止检查。保留旧执行范围指纹与任务定义，避免升级期间两项任务无法交接。

校验每个日历触发器的随机延迟，并核对空闲运行与网络前置条件。Windows 导出时省略的默认值与显式默认值等价。校验只读，不自动重装或触发任务。

### ADR-061　PDF 截断只定位一次字母边界

一行过长时，数字句点可能是序号、小数或句末。预先记录首个字母的字节位置，候选句点只比较位置，不再从头查找。数值后带空格时的回退位置可能落在一个多字节字符内部，改用可失败的切片并跳过无效边界。保留拒绝半截金额、整行表格、继续寻找后续可用行的规则。页数、字符预算和工作进程协议不变。

### ADR-060　过期快照只按已登记的文件身份清理

扫描缓存只认领普通文件。路径被替换成目录时，即使目录名称与旧登记相同，内部文件也不属于该登记。清理禁止递归删除，待写路径不能由其他调用者移除。内容寻址的快照在删除前复核文件名中的哈希。创建、读取、保留和过期校验共用 `types` 中的文件名规则。

恰满七天仍可恢复，超过截止时刻才允许清理。持有同一配额锁时按批移除过期记录，逐文件核对路径与时间预算，一批只保存一次台账。部分失败时，已完成的移除仍需落账。中断后重查磁盘，保留同名但内容已变化的文件。存储结构、旧包可读性与归档保留边界不变。

### ADR-059　空写事务释放锁，恢复判断核对实际发布

SQLite 的立即写事务在回滚日志模式下，即使没有改动，提交阶段仍可能等待正在读取的连接。打开已初始化的库、回收中断任务和清除过期引用均保留原来的写入互斥。没有任何改动时显式回滚，确有变更才提交。已清空的字段不再重复写入。数据库仍保存空值，容量统计按 SQLite 实际字节长度计算，覆盖三种数据库编码。

日期存在但没有当前发布指针时，未发布的冻结输入仍有恢复价值。清理和回退核对同日、同范围且已成功发布的指针。历史告警也保留到有效发布，个人摘要键按字面前缀匹配。没有任何日期行的旧式发布记录仍可核验文件。

只读健康连接的 SQLite 文件映射窗口取文件大小的一半，上限 128 MiB。系统不支持映射时保留普通读取。该选项只影响当前连接，仍检查完整性、发布哈希和历史异常。历史查询按已有日期索引读取，直接借用当行正文。只对结果中的告警按日期和运行编号排序。

判定一次失败是否已恢复时，按实际时刻比较带时区的时间戳，保留微秒精度。同一天先后发布多次只计一次恢复。预览和模型自检的失败继续计入调用与失败统计，不能在明细压缩后凭空生成未发布的正式日报告警。

### ADR-058　一次读取当前发布编号，逐条投影历史告警

健康检查在一个只读事务中读取历史发布和待恢复运行。历史日报表按日期建立索引，运行编号位于大段正文之后。用每条运行的编号反查整张日报表会重复遍历正文所在的数据库页。改由 SQLite 一次收集当前发布编号，用集合成员关系判断当前运行。保留没有发布时按时间与行号选择最新尝试的规则。

查询层逐条传递候选记录，恢复模块只保留告警结果。这样保留了原有数据格式、锁范围和历史库兼容性，无需增加索引或持久化一份可能过期的告警副本。回归使用 SQLite 的 `FullscanStep` 计数，不依赖机器速度。其他检查覆盖同日重复尝试、无效标记、重复指针、空指针与已替代运行。

## 2026-12-12 至 2026-12-13　三项补充决议

### ADR-057　保留原始来源，按实际 Office 格式解析

用户允许扩展名与实际格式对应不同解析器的 Office 文件进入日报及模型材料。`ParserBackend::for_result` 核对格式归属，`scan::office_route` 根据当前配置为原始名称和实际格式计算共同允许的路径。沿用两种格式中更小的文件上限和更短的超时，从同一次操作开始计时。两者都要满足允许列表、忽略规则和旧格式开关。保留原始路径、扩展名、大小和内容哈希。成功结果记录识别格式、实际解析器及执行通道。

解析器按容器签名和主文档部件识别内容，拒绝有歧义的类型声明及明确声明为不支持的主文档类型，包括伪装成普通文档的 XLSM、DOCM 和 PPTM。已有的精简 XLSX 样本仍可读取。识别格式后，超时和解析失败也归到实际解析器。Office 文件不能跨到文本或 PDF 通道。CSV 沿用原有的文本回退。

候选格式及其限制进入单文件缓存指纹。初次解析、缓存命中和扫描快照复用都要通过当前候选规则。新旧数据仍共用 v4 缓存结构。模型发送前与待发布时核对冻结材料和两次配置，撤销实际格式许可后停止使用该材料。历史正常格式保留原有 `rust_office_process_v3` 通道，已发布文件仍按已存字节修复。

### ADR-056　按本次请求和计划的实际写入峰值预留空间

`ModelRunner` 仍先查已验证的成功响应。需要发送时，主请求、精简和重试各自使用已经校验的请求字节及其对应计划。`SnapshotStore::stage_model` 统一负责核对、预留和安装。原路径在处理区内、登记完成、哈希及字节均一致的快照沿用现有占用。损坏、未登记、重定向或正在写入的文件不能抵扣预留。

设 `R`、`P` 分别为本次还要新写的请求和计划字节数，`S` 为最大响应的两倍。按写入顺序取 `max(2R, R + 2P, R + P + S)`。前两项覆盖暂存文件与目标名同时存在，最后一项覆盖请求和计划已保存、响应正在落盘。每次提交把新占用从预留转入实存。传输期间保留响应空间和台账登记空间。台账按当前时间戳、相对路径、已保存及待安装状态的实际 JSON 长度计算，包括响应暂存文件。

先核对来源权限，再预检容量和准备传输。登记调用后回读请求与计划，发送前再次核对权限和剩余时间。发送前失败、发送后结果未知、旧响应复用分别沿用原有审计语义。重新取得处理锁后，只清除确认未落盘的待写登记。已存在的路径逐一计费并保留原创建时间。恢复时先保存对账结果，再在内存中完成旧待写项，避免 `true` 改为 `false` 多出的字节阻止打开已满的台账。

处理区在创建暂存文件之前，先把目标和暂存路径一起登记为待写。只有独占创建成功后，当前写入方才取得暂存文件的清理权。这样中断发生在创建前、创建后或建立硬链接后，下一次持锁启动都能核对实际路径。普通报告发布仍使用原目录的常规暂存文件。

这项决议更新 ADR-050 中按主请求估算的规则。1 GiB 总额度、72 MiB 控制池、保留期、数据库及历史快照格式保持不变。

### ADR-055　按编译入口和顶层模块审查复杂度增量

在 `c767aad4` 上，134 个生产文件共 31,797 行，距离原上限只有 3 行。注释和格式也占用额度，不同业务模块之间可以互相抵消。改用[模块基线](../../rust/daily_report/tests/architecture_contracts/complexity.json)单独记录 4 个入口和各自顶层模块，共 33 组。保留总行数和文件数供核对。此决议取代早期全仓总行数上限。

沿用依赖分析读取的 Rust 语法树和测试代码排除范围。模块声明决定归属，子模块汇总到顶层，入口文件的公共定义归入该入口。`statements` 统计代码块内语句，`branches` 统计条件、循环、匹配分支和守卫、短路逻辑、`?` 与 `let else`，`nesting` 记录条件、循环与匹配表达式的最大语法嵌套层数。两项分析共用 `vec!`、`json!` 等常用宏的参数解析。未知宏的参数、宏展开生成的代码和运行时数据规模不在统计范围内。

任一指标变化、缺少基线或遗留已移除模块都会触发检查失败。降低复杂度时同步收紧基线，避免将减少的代码留作将来的隐性余量。确实需要新增逻辑时，先复核调用方与可删除的重复代码，补充行为测试，再把涉及模块的实测值和变更理由一并提交。测试只读取基线。这样各模块可以独立开发，复审时能直接看到变化。

## 2026-12-12　恢复、解析与验收边界

### ADR-054　两个公开日报入口指向同一函数

命令行调用 `run_report`，已有 Rust 调用者也使用 `run_daily`。保留两个名称及模块路径，用公开重导出删除只转发参数的函数。两条路径共用日报模式、个人配置和截止时间检查。`daily_entry_points_share_one_function_item` 让 Rust 编译器核对函数类型，再次引入独立转发函数会导致编译失败。

### ADR-053　模型计划的每个材料块必须来自同一次冻结

冻结输入和模型计划各自的指纹可以同时有效，但包含不同的来源。`PersonalInput::planned_selection` 按来源编号索引外层材料，逐项核对计划中的来源信息、权限路径、正文、优先级、证据与范围。允许计划只选部分材料，选材统计和遗漏说明可与外层不同。出现缺失或错配时返回 `SNAPSHOT_CONTEXT_MISMATCH`，保留输入，停止预留、发送和发布。

`PersonalTransport` 直接使用已核对的计划材料。请求准备、发送前与待发布文件的权限复核共用 `evidence::require_permission`。存在文件来源时，同时要求原配置和当前配置允许使用该路径。无文件来源不要求配置。发布时仍按冻结版本决定补充材料的处理，已发布内容的按字节修复保持原规则。

### ADR-052　复用检索触发器定义，每次读取数据库实际状态

报告库的三张表各有新增、修改、删除三个触发器。`SEARCH_REVISION_TRIGGERS` 首次使用时构造九条固定定义，开库、校验和搜索共同借用。每个事务仍读取实际结构和元数据。开库一次查询两项元数据的数量，触发器缺失时保留数据库身份并刷新修订号。无触发器且无检索元数据的历史库保持原样。

普通全文索引以 `search_content` 视图为重建依据。增量写入保留直接绑定内存字段的优化。三种数据库编码均用视图重建对照七列词元长度、相关性分数、空字符、分隔符与结果顺序。短语索引依赖稍后写入的位置表，仍按原事务顺序处理。

同机 Windows 调试构建的对照实验如下。单位为毫秒，按热缓存重建进程总耗时的中位数计算。每组各预热两次，交替运行。两组基线分别计量。三种输入的查询结果一致。

| 合成报告 / 片段 | 直接绑定（12 轮） | 逐条从视图写入（12 轮） | 直接绑定（10 轮） | 读取视图再绑定（10 轮） |
| --- | ---: | ---: | ---: | ---: |
| 短文本 1,100 / 3,300 | 474.80 | 862.19 | 458.29 | 515.70 |
| 混合日、周、月报 494 / 1,754 | 469.43 | 706.01 | 419.67 | 453.00 |
| 长文本 90 / 180 | 356.15 | 408.95 | 368.09 | 383.10 |

### ADR-051　调用记账只读取事务需要的列

`Store::reserve_call` 在原写事务内读取生成编号、业务范围与目标日期，按运行编号登记个人计数。`finish_call` 只读取可空的原使用记录。删除先取整行、转换为动态 JSON 对象、再逐个索引和补空字符串的路径。完整的运行与调用查询接口仍供审计、恢复和外部调用者使用。

预留计数、调用插入和阶段变化由同一事务提交。历史空使用记录按空对象处理，原有作业、请求审计和预算字段不能被响应覆盖。数据库结构、尝试次数和失败码保持不变。

### ADR-050　执行模型计划时复用已经校验过的请求字节

`PlannedStep::checked` 先核对提示词和结构哈希，再将重建的请求与冻结请求逐字节比较。返回的字节直接供执行器计算请求身份、比对已有响应、检查容量、保存快照和发送。一次执行中重试仍复用相同字节，避免每次尝试重新编码。容量仅在新请求发出前检查，已保存的成功响应可在容量降低后继续复用。

个人日报的写入预检与实际快照写入共用 `write_reservation_bytes`。当时预检按主请求估算空间，实际写入按各文件预留空间。该估算规则后由 ADR-056 更新。

### ADR-049　报告锁保留两种访问模式，共用一次系统调用实现

`ReportLock` 通过 `LockMode` 选择共享探测或独占获取。Windows 始终立即尝试锁定首字节，与历史程序保持互斥。成功的探测同样由 `ReportLock` 持有，Rust 在 `drop` 时调用统一的解锁逻辑。探测只将锁冲突视作占用，其他探测错误保留原来的 `false`。真正获取锁时仅冲突才等待，其他系统错误向上传递。

健康结果文件由 Rust 与 PowerShell 使用整文件互斥，继续单独处理。将其改为首字节锁会改变现有协作方式。

### ADR-048　构建目标从受验证的输入清单读取

`rust/build-inputs.json` 的 `target` 供编译、静态运行库参数、依赖筛选、二进制位置和发布清单使用。Windows 脚本先按字符串类型和大小写验证受支持的平台，错误配置在依赖准备之前终止。编译器实际目标和成品校验仍提供独立证据。

手动触发现有持续集成工作流时，在临时目录构建候选包并执行篡改测试。打包使用 `prepare_rust_dependencies.ps1` 校验的完整 PDFium 目录，其中包含动态库、许可证及声明。构建脚本已经运行三项独立包验收。推送和拉取请求沿用常规工作区检查，以免每次都重复编译静态发行版本。该工作流不上传成品、不更新生产任务。

### ADR-047　历史验收只读取基线数据

`tests/windows_kernel_v2_recovery.py` 内置历史包所需的清单验证。保留旧包的协议字段别名，逐项核对路径、大小、内容哈希，最后枚举目录核对文件集合。候选包再检查 v2 格式和图片识字开关。基线目录不再提供可执行代码。当前包的正式发布验证器要求新字段，无法直接代替历史协议检查。

两个独立 Windows 验收入口都依赖 Python 断言。优化模式会移除断言及其中的调用，因此在导入验收依赖之前明确退出。持续集成先运行标准库测试，再加载合成文档所需的四个固定版本。完整验证依赖清单引用同一份版本定义，保留独立图片识字验收使用的 Windows 扩展。

### ADR-046　PDF 成功记录必须能证明对应的提取方式

`PdfPageAudit::all_pages_are_images` 统一校验图片识字的资格。工作进程将检查结果直接积累到要返回的页审计，调度、协议和缓存复用同一判断。它要求整份文档的每一页都已检查、没有可用文字且确实有图。未检查完、图片状态未知和空白页均不能作为识字成功的证明。

公开 PDF 协议和底层缓存都支持原生显式选页。协议与缓存共用 `validate_extraction_ranges`，同时检查全部选页边界和输出来源标签，包括没有产生摘录的页。`ParsePayload::valid_for` 依据页观察验证文字或图片提取结果，中断观察继续按协议接受部分结果。

当前扫描器只为图片识字指定选页。`CacheHits::take_for_scan` 在交付给调度器和快照回放之前，排除原生文字和负项，移除不匹配的命中凭据。调度器从已验证的实际页观察恢复分类状态。旧缓存中证据不足的记录按未命中处理，结构与冻结历史保持不变。

### ADR-045　显式配对冻结输入与模型计划

`model::plan` 定义三代计划版本，`run::personal::input` 用 `InputFormat` 选择预期计划和报告结构。加载时逐项核对，取消版本加一的推断。模型层无需了解输入文件。提示词版本另有自己的含义，仍由 `FrozenStep` 解释。

| 输入 | 模型计划 | 报告 | 发布前材料权限与保留规则 |
| --- | --- | --- | --- |
| v5 | v6 | v5 | 保留历史引用处理和缺省指纹字段 |
| v6 | v7 | v6 | 可剔除失去权限的未引用补充材料，保留缺口 |
| v7 | v8 | v6 | 独立附件保留全部准入材料，任一材料失去权限即停止发布 |

两种报告都用 v6 存储时，仍由冻结输入区分渲染方式。公开的 `report()` 保留未知版本的原始投影行为。正式续跑由加载入口拒绝未知版本，保持指纹、版本、提示词与上下文的校验顺序。

### ADR-044　同一次任务读回只解析一次

安装、检查与捕获回滚材料的入口使用 `Get-ReportTaskDifferences -RequireOwned`。实际任务先解析一次，先核对归属，再解析计划、逐项比较。仅读取字段的调用方直接使用 `ConvertFrom-ReportTaskXml` 的 `Fields`，删除旧字段转发函数。需要单独校验归属的删除和回滚路径继续独立校验。

回滚在替换动作后和重新启用后分别读取任务。`Assert-RestoredTaskDefinition` 在每次读取时验证静态配置、执行动作和权限，保留阶段对应的错误。跨时点缓存任务对象会漏掉其间的外部修改，因此只共享比较规则。任一时点发生偏差，两项任务均保持停用。

### ADR-043　按文件的有效超时确定缓存身份

`Candidate::timeout_ms` 先读该扩展名的设置，缺省时取通用超时，图片识字请求再取与 15 秒的较小值。单文件缓存键和解析器执行使用同一结果。PDF 分类超时继续独立参与身份。把全部扫描配置放进单文件键会使无关扩展名和并发数的修改导致无效重算。每次调度的剩余时间只约束本次执行。

旧键缺少有效超时，无法证明适用，升级后首次访问需要重新解析。保留 v4 库结构、已存记录和冻结报告。以后只改变 `.md` 的有效超时，`.txt` 可继续复用。超时等价时，即使扫描快照需重建，单文件仍能命中。

### ADR-042　写入缓存和绑定快照使用同一条记录

同一缓存键只能对应一种结果。待写入的 `EncodedEntry` 只存键、内容、哈希和可选解析列。解析列存在时，写入解析表，否则写入 PDF 负缓存表。移除同一对象中独立维护的 `CacheReference`，避免快照按一个类型绑定、数据库按另一个类型写入。序列化快照中的 `CacheReference` 仍保留，供跨次读取核验。

快照优先匹配本批写入。新类型不符即拒绝整批，禁止回退到同键旧命中。事务仍在插入前清除另一张表中的同键行。两张表具有不同列与更新规则，分别保留准备好的参数化写入语句。测试双向替换同一键，同时检查拒绝后的原记录及成功后的唯一记录。

### ADR-041　保留每个批次边界的独立断言

历史压缩工具的测试统一通过 `scan_until_task_running` 模拟时钟、文件访问和计划任务状态。四个用例独立声明输入规模、任务状态序列及期望读取范围，分别保护文件数阈值、字节阈值与两种计数互不重置。测试直接调用已落地的接口，移除开发阶段的接口存在性检查。这样任何缺失接口仍会在实际使用处导致失败。

### ADR-040　一次定义中断调用的状态变化，分别选择恢复范围

`store::calls` 定义从 `reserved` 到 `unknown` 的唯一更新语句，同时写入 `CALL_RESULT_UNKNOWN` 和结束时间。`Store::resume` 在校验可恢复性后限定运行编号，`Store::recover_interrupted` 使用与历史告警及回滚检查相同的个人标记条件。后者只匹配标记 `5`，不会处理旧标记和无标记记录。各入口仍在原事务中同时更新运行与调用。

将两种入口合成一个“可选运行编号”接口，会让漏传编号扩大写入范围。共享更新语句能保留两个显式范围。已发布日报查询直接将五列读入 `PublishedDailyRow`，保留空值、正式版本指针和历史回退顺序。混合运行测试检查两次恢复后的状态、时间和其他行的完整内容。架构检查限制中断错误码的写入归属。

## 个人日报配置与归档决议

### ADR-036　报告锁采用个人配置和剩余工作时间

个人日报开库和进入运行时各申请一次报告锁。`Recovery::personal_lock_wait_until` 取有效的 `lock_wait_seconds`、5 秒和 270 秒工作预算剩余时间的最小值。零等待会立即尝试一次。锁仍被占用时返回 `REPORT_ALREADY_RUNNING`，取得运行锁后才恢复中断步骤或创建新日报。处理缓存锁及显式输出修复的锁有各自的等待规则。[锁等待策略](../../rust/daily_report/src/config/schema.rs) · [实际争用测试](../../rust/daily_report/tests/cli_config.rs)

### ADR-037　运行代码定义缺省值，示例标注大材料覆盖

模型输出和请求的内置上限为 2,048 个词元和 160,000 字节。个人大材料示例显式选择 8,192 个词元及 1,600,000 字节。历史快照上限采用内置 512 MiB，个人处理缓存继续按 7 天及 1 GiB 运行。扫描器统一提供 `~$*`、`*.tmp`、`.env*`、`*.key`、`*.pem` 五条缺省忽略规则，以最终配置中的显式名单为准，空列表可清空规则。多文件配置默认追加列表。覆盖文件要清空基础名单时，需用 `scanner.dynaconf_merge: false` 替换扫描配置节，并重列要保留的设置。11 个历史 `summary_*` 字段保留读取、校验及原指纹语义。[配置示例](../../config/settings.example.yaml) · [旧配置指纹和容量测试](../../rust/daily_report/tests/config_defaults.rs)

### ADR-038　退役开发资料保留可逐字节还原的副本

旧扫描库脚本的仓库副本、旧日报测试清单与 6 个样本、17 个旧扫描契约样本及 1 个基准清单共 26 个文件，按工作树原始字节及相对路径归档。9 个现行样本、三个历史模板和 PDF 基准有各自的使用或保留契约。旧发布包及其工作进程、冻结输入、模型响应、业务库、已发布文件和历史原件包继续服务原有恢复路径。[归档、逐文件清单和还原命令](../archive/README.md#2026-12-06-退役开发资料)

### ADR-039　共享构建文件校验，分别计算应用与解析器身份

两份 Rust 构建脚本共用文件读取与哈希方法。目录按稳定顺序遍历，普通文件以相对路径、零字节、8 字节小端内容长度和原始字节计入哈希。进入目录或读取文件前检查链接及 Windows 重解析点。解析器纳入实际参与来源和覆盖缺口生成的 `run/input.rs`，并按清单排除 6 个仅用于测试的独立文件。生产文件内的测试仍随整文件计入。应用身份包含解析器身份、全部应用源码和模板。编译器、构建配置和可选 OCR 等参数继续参与解析器身份。[构建实现](../../rust/build_identity.rs) · [解析器输入清单](../../rust/parser-inputs.json) · [真实增量构建测试](../../tests/test_parser_content_identity.py)

新解析器按新身份查询成功解析记录、失败或无文字的 PDF 记录及扫描快照，同一数据库可以保留新旧条目。发布和回退使用同一次构建的主程序与 PDF 工作进程。已发布输出按业务库原文恢复，未完成的运行按冻结输入、计划版本、原配置和已审计响应继续处理。不同程序目录须指向相同的有效补充材料目录 `report.notes_dir`。再次发送冻结材料前仍校验当前来源权限。


## 四轮治理决策（2026-12-06）

### ADR-026　用 Cargo 实际编译入口校验架构覆盖

语法树检查为每个产品入口列出模块、分层和循环依赖。Cargo 也会自动发现 `src/bin` 下的程序。只从检查清单出发，新增程序可以完全绕开这些约束。

保留每个入口的显式架构策略，用离线 `cargo metadata` 把编译入口与策略清单逐项比对。建图也直接读取 Cargo 标记的库或可执行程序类型，文件名为 `src/bin/tool.rs` 的入口同样受入口层约束。测试、示例、基准和构建脚本由各自的验证入口负责。按目录扫描会遗漏 Cargo 自定义的目标路径。

### ADR-027　个人日报的时间预算由恢复配置统一定义

`Recovery` 同时为个人配置加载、启动和恢复执行提供时间预算。日报允许 270 秒启动工作，300 秒内收尾。处理中的报告锁最多等待 5 秒，并受剩余工作时间约束。历史配置仍可指定自己的运行时长、工作线程数与锁等待。

直接在各调用点读取可变的配置字段，会改变已建立的运行时硬上限。复用现有 `Recovery` 类型即可让调度、健康检查读取的有效配置和程序实际使用的上限一致。调度额外预留的一分钟以及文件系统、SQLite 的独立超时各有自己的用途。

**当时的基线**　个人配置可保存 0.25 秒。历史打开路径读取该配置，个人日报启动和执行路径使用固定的 5 秒上限及剩余工作时间。两处采用较短配置值的决定已于 2026-12-06 实施，见[ADR-036](#个人日报配置与归档决议)。

### ADR-028　让配置状态与模型容量检查使用同一组证据

模型上下文容量和已验证的输出容量必须同时存在。`Llm::verified_token_limits` 向规划器返回两个数，配置检查和任务计划据此报告容量是否齐备。实际请求仍由 `model::plan::request_limit` 核算预留量、请求大小和输出上限。四种字段组合固定了原有的错误顺序和消息。

### ADR-029　共享待处理记录条件，分别决定恢复和回滚范围

报告库的三条查询共用成功、被替代、历史覆盖发布这三类排除条件。恢复和健康统计还共用可恢复阶段；回滚只检查准备或生成中的未决模型调用。把三条查询合成一条会改变已落库正文的处理。查询仍在原事务内执行，恢复优先选择已落库正文的排序也保留在原查询中。

### ADR-030　历史压缩每一遍处理独立计数

压缩工具的清单扫描、回退预检和实际处理都使用同一批次计数器。每 100 个文件或累计 256 MiB 复查任务窗口，两个阈值同时达到时只复查一次。回退预检与恢复各自从零计数，两遍之间单独复查。文件去重按组计算检查点，继续由去重工具负责。

### ADR-031　共享 PDF 检查顺序和首个文字页

工作进程响应与扫描缓存都依赖计划内的页码顺序。`PdfPageAudit::first_text_in_prefix` 核对已观察的页码前缀，返回首个文字页。协议层继续核对请求和实际工作量，缓存层继续核对分类窗口是否完整以及摘录位置是否有效。中断时的部分观察可随响应返回，只有完整的无文字观察才可用作无文字缓存记录。合并整套响应和缓存校验会混淆这两种用途。

### ADR-032　解析器的持久字符串在枚举声明中定义

`ParserBackend`、`WorkerLane`、`ParseStatus`、`DiagnosticStage`、`ErrorCode` 共有 61 个供协议、缓存和诊断使用的标签。私有 `wire_enum!` 用每个变体的一处标签同时生成 JSON 名称和可在编译期调用的 `as_str()`。独立契约测试固定历史拼写、顺序、未知值错误和反向解析。架构检查识别这项宏声明，使通过重导出访问枚举的依赖仍归到定义模块。

### ADR-033　从冻结的提示词标签取得配套模板和精简规则

历史 v6 计划在 `legacy_prompt` 中按缺省标签或标签 2 至 7 取得模板、篇幅规则和精简步骤。600 字摘要使用 4→5，1,500 字摘要使用 6→7。显式空值仍按不支持的标签报错。七份模板有来自基线的固定指纹，请求重建分别验证 LF 和 CRLF 换行。身份校验保留多项输入同时出错时的错误顺序。详细与限长计划使用各自已冻结的发布要求。

### ADR-034　运行入口统一读取有效报告模式

日报生成、健康检查和任务计划使用 `AppConfig::personal_scan()` 判定个人模式。任务计划通过配置的 `daily_cache_dir()` 取得个人处理目录，历史证据模式选择归档目录。健康任务直接调用现有的任务定义生成器。任务类型、对外字段和执行范围指纹继续由各自契约测试约束。

所有者检查复用依赖图已经读取的 Rust 导入和作用域。检查覆盖从指定模块直接或分组导入类型，再以 `Alias::member` 使用成员的写法，适用于个人模式判断、数据库打开和固定时区构造。它按导入来源区分同名类型，并识别泛型参数和局部类型的遮蔽。正常调用可以先保存 `personal_scan()` 的返回值再作判断。临时在健康模块加回使用类型别名的模式判断，即使保留合法调用，检查仍指出该模块越过了配置边界。多级重导出后的别名和不透明宏展开仍属于这项所有者检查的覆盖边界。

### ADR-035　按触发器核对 Windows 计划任务的开始日期

读回任务 XML 时统计全部触发器，为每个日历触发器解析时刻、重复规则、限制和开始日期。两侧日历定义集合相同时，按定义配对，重复的同一定义按开始时间逐个比较。相同定义允许提前生效。定义集合不同时，仍分别报告定义差异并沿用原有的汇总日期比较。这样，11:00 触发器提前一天生效时仍会发现 23:00 触发器推迟一天的问题。公开差异字段保留原格式。

兼容显示有一处限制。两个触发器对调起始日期时，判定为不匹配，`calendar_dates` 的 `Actual` 和 `Expected` 仍展示去重后的日期集合，可能出现相同文字。核对具体触发器时查看各自的 `StartBoundary`。

## 三轮系统治理决策（2026-12-05，分支 `Aspirin86942/arch-deentropy-20261205`）

本轮基于本地 `main`（`8e1ae9cc`），按「单一真相来源 → 深度模块解耦 → 全工作区子模块零环 → 工具链与 CI 门禁固化」的顺序以 8 个原子提交推进，全部历史回放、数据库 Schema、PDF 协议 v1、退出码及运维边界保持兼容。

### ADR-019　收口个人存储契约并修正保留期与路径边界（`328f7f7e`）

- **背景**：`processing_cache` 快照子目录与锁名、快照文件名语法、`personal_run:` 标记和明细字节估算在 `operations/rollback`、`run`、`maintenance/retention`、`store` 间重复拼接；`store/personal.rs` 以字符串字典序比较带微秒的 RFC3339 时间戳导致精度边界错误；`evidence.rs::comparable` 未处理 Windows `\\?\UNC\`；`store::file_sha` 误把 `BACKUP_PATH_REDIRECTED` 吞并并重复校验重定向；`store/periods` 与 `store/reports` 互调成环。
- **决策**：在 `processing_cache` 封装 `SNAPSHOTS_SUBDIR`、`snapshots_dir`、`acquire_lock` 与 `infra::locking::is_lock_filename`；在 `snapshots.rs` 统一文件名解析与路径生成并删除死函数 `reject_redirects`/`fingerprint`；`store/personal.rs` 改用解析后的 UTC 时间与固定 6 位微秒格式比较，拆分 `compact_personal_until` 保留 `is_resumable_unpublished_run` 语义，统一 `PERSONAL_RUN_MARKER = "5"` 与明细字节 SQL；增加 `Store::quick_check()`，删除 `store::file_sha`，将 `read_run`/`daily_pointer` 下沉至 `store/queries.rs` 消除子模块环；`evidence.rs::comparable` 复用 `strip_verbatim_prefix`。
- **Deletion Test**：移除 `store::file_sha`、`snapshots::{reject_redirects, fingerprint}` 和 `operations::display_path` 后，调用方直接使用规范原语且消除了错误码掩盖。

### ADR-020　分离冻结个人日报规划、执行与渲染并清理死代码（`f6836adb`）

- **背景**：`model/` 内部存在三向子模块环；`run/personal.rs`（803 行）混杂 v5/v6/v7 输入分派、历史兼容与网络传输；活动模板文件名与 `include_str!` 在 `reports/personal`、`operations/doctor` 和 `run/personal` 间重复；多处遗留不可达代码（`finish`、`audited_calls`、`TransportFailure::retryable`、`HttpResponse.retry_after`、`FrozenCall`、`RecoveryInputs`）增加阅读负担。
- **决策**：将 `model/plan.rs` 独立为纯叶模块，拆分 `model/personal/{planner,step,validation}` 与 `model/runner.rs` 并将 `model/mod.rs` 缩为 9 行门面；将 `run/personal.rs` 拆分为 `run/personal/{mod,input,legacy,transport}` 并以显式 `InputFormat::{LegacyV5, DetailedV6, BoundedV7}` 分派；用 `active_template!` 宏统一活动模板嵌入并由 `doctor` 复用；在 `types` / `config` / `lib` / `reports::personal::material` 统一 `MAX_HTTP_RESPONSE_BYTES`、`valid_endpoint_url`、4 项可重试网络错误码、附件链接规则及范围格式化；删除上述 6 组已核实死代码。
- **兼容验证**：3 份历史保留包回放逐字节一致，9 项合成事实定位全通过，远程请求为 0。

### ADR-021　跨包统一解析审计、路由与来源校验并切断 `reports -> scan`（`9af319d4`）

- **背景**：`daily_parsers/src/text/daily_text.rs` 维护了与 `AuditTextBuilder` 平行的 `TextOutput`；错误码/阶段字符串、扩展名到后端映射、verbatim 前缀剥离、文件身份哈希和 64 位小写 SHA-256 校验在三个包内多处复制；`reports/data.rs::ReportSource::from_scan` 让领域层 `reports` 反向依赖 `scan`。
- **决策**：为 `AuditTextBuilder` 补充 `push_exact`/`set_encoding` 并强制 `MAX_RANGES_PER_UNIT` 后删除 `TextOutput`；新增 `ErrorCode::as_str()`、`DiagnosticStage::as_str()`、`ParserBackend::{for_extension, is_legacy_extension}`；将 `strip_verbatim_prefix`、`file_identity_sha256`、`source_version_from_metadata` 与 `daily_parsers::valid_sha256` 收口为三包唯一实现；在 `pdf_worker/src/ocr/inference.rs` 缓存构建清单；收敛 `office/` XML 反转义、小端读取与图表常量；删除死类型/函数 `ScanSource`、`ReportSource::from_scan`、`TEXT_FILE_TYPES`、`settings/context.rs`、`pdf_worker_path()` 与无用发现守卫字段。
- **架构收益**：永久切断 `reports -> scan` 边，净减 99 行生产代码，OCR 全目标编译保持 0 警告。

### ADR-022　解耦检索、发布与命令分发并强化 SQLite 重定向拦截（`13f8d08f`）

- **背景**：`search/` 存在内部子模块环；`publish` 仅为不可变原子落盘依赖 `processing_cache`；`infra/sqlite.rs` 未对读写连接统一拦截重解析点；`health.rs::check_reports_db` 与 `main.rs::execute` 过长。
- **决策**：将 `search.rs` 拆出无环的 `search/{types,extract,render}` 并复用 `reports/period.rs` 字段清单；将无配额的 `write_immutable_file` 迁入 `infra/fs.rs` 彻底切断 `publish -> processing_cache`；在 `infra/sqlite.rs` 对 `reports.sqlite3` 与 `report_search.sqlite3` 均执行重定向拦截；统一 `publish::daily_report_path`、`Schedule::health_task_name()` 与 `App::acquire_report_lock()`，并分解 `health.rs::check_reports_db` 与 `main.rs::execute`。
- **兼容边界**：保留检索索引 v7、`logs/.health-publish.lock`（`File::try_lock()`）、先附件后正文发布顺序及 CLI 退出码 `0/1/2/3`。

### ADR-023　消除三个 Rust 包全部内部子模块循环（`8d6c983a`）

- **背景**：二轮实现了顶层模块 0 环，但三个 Crate 的父子/兄弟模块之间仍残留多处内部循环（如 `settings`、`text`、`office`、`discovery`、`pdf_worker/excerpt`、`scan/{mod,cache,allocation}`、`config`、`store`、`run`、`reports/personal`）。
- **决策**：为共享纯数据结构、常量和无状态规则提取精简叶模块（`settings/base`、`text/common`、`office/common`、`office/spreadsheet/model`、`discovery/filter`、`pdf_worker/src/excerpt/text`、`scan/snapshot`、`scan/cache/types`、`scan/allocation/types`、`config/schema`、`store/core`、`run/app`、`reports/personal/types`），将 `scan/cache.rs` 剩余 SQL 移入 `storage.rs` 并由 `ScanCache::check_existing` 承接健康检查读取，同步将 `daily_report/src/run/app.rs` 纳入 `rust/parser-inputs.json`。
- **结果**：`daily_parsers`（40 节点）、`pdf_worker`（13 节点）、`daily_report` 库（94 节点）与二进制入口（9 节点）共 156 个节点全部收敛为 **0 环**。

### ADR-024　收敛 Windows 发布脚本、历史维护工具与 Rust 测试基础设施（`f004a545`）

- **背景**：14 份 PowerShell 发布/运维脚本重复定义文档清单、版本号校验、SHA-256 与构建身份断言；`scripts/prepare_rust_dependencies.ps1` 缺少严格模式与临时校验落盘；两份历史维护 Python 脚本存在全局模块状态污染、10 处私有符号导入与句柄泄漏；Rust 测试存在 4 份重复本机 HTTP 替身、已退役的 `schema_version: 3` 测试分支及仅剩 1 行转发的 `store/locking.rs`。
- **决策**：在 [`scripts/release_common.ps1`](../../scripts/release_common.ps1) 统一 `$ReleaseDocs`、`Test-ReleaseVersion`、`Get-LowerSha256`、`Assert-ReleaseBuildIdentity` 与带 `finally` 清理的 `Write-ReleaseJson`（全部 14 份脚本保持纯 ASCII 无 BOM 且不破坏历史回滚包）；加固 `scripts/prepare_rust_dependencies.ps1` 并修正 `scripts/README.md` 漂移；提取仅依赖标准库的 [`scripts/_historical_artifact_common.py`](../../scripts/_historical_artifact_common.py) 并统一 `scripts/verify_rich_facts.py` 只读 SQLite URI；Rust 侧提取 [`tests/support/http_stub.rs`](../../rust/daily_report/tests/support/http_stub.rs)，清理退役模型分支，修复 `cargo test --examples` 重复声明，并在迁移测试调用方后删除 `rust/daily_report/src/store/locking.rs`。

### ADR-025　固化子模块零环、跨工具链单一真相与 Windows CI 门禁（`91aa3bfc`）

- **背景**：仅有顶层模块检查无法阻止子模块再次成环，也无法自动发现活动模板、发布清单、`build-inputs.json`、`Cargo.toml`、示例配置与 PowerShell 编码之间的漂移。
- **决策**：扩展 [`rust/daily_report/tests/architecture_contracts.rs`](../../rust/daily_report/tests/architecture_contracts.rs)（含 [`namespace.rs`](../../rust/daily_report/tests/architecture_contracts/namespace.rs)）至 23 项测试：新增四入口 156 节点子模块 Tarjan 无环检查及正反回归样例；收紧分层边界（`reports` 禁依赖 `scan`、`publish` 禁依赖 `processing_cache`、`snapshots` 仅允许 `{infra, processing_cache, types, ReportError}`）；将生产源码上限从 `31,906` 收紧至 **`31,800`** 行；新增跨三包 `\\?\UNC\`、`Connection::open(`、`.cache-ledger.json`、锁名前后缀、`personal_run:`、活动模板单点嵌入与发布清单字节同步、`build-inputs.json` vs `Cargo.toml` 8 项依赖与 `pdfium_7881` 同步、`config/settings.example.yaml` 校验及 14 份 PowerShell 纯 ASCII 无 BOM 检查；在 [`.github/workflows/rust-gates.yml`](../../.github/workflows/rust-gates.yml) 补充 OCR 编译、`cargo test --workspace --examples --locked` 与 5 套隔离 Windows PowerShell 回归；在 [`docs/contracts/scanner-context-v1.md`](../contracts/scanner-context-v1.md) 订正 PDF 协议为 `v1` 并显式标注历史 PyO3/v1 Schema 适用边界。

### 三轮待确认事项（Deferred / Product & Authorization Required）

此表保留 2026-12-05 的建议及授权状态。第四项的生产切换已于当日完成。前三项于 2026-12-06 获确认，按新决议在隔离分支完成实施和离线验收。[ADR-037 至 ADR-039](#个人日报配置与归档决议)

| 事项 | 现状与架构影响 | 建议动作与前置条件 |
| --- | --- | --- |
| 配置默认值与 `DEFAULT_IGNORED_PATTERNS` 对齐 | `config/settings.example.yaml` 与 `config.defaults.json` / `scan/config.rs` 存在已知漂移（默认忽略模式缺少 `.env*`/`*.key`/`*.pem`；`llm.max_tokens` 8192 vs 2048；`max_request_utf8_bytes` 1.6M vs 160K；`snapshot_max_mib` 8 vs 512；`ScannerSettings` 保留 11 个无操作 `summary_*` 字段）。改动会影响 `AppConfig::fingerprint` 与 `SnapshotRules` 摘要。 | 由产品确认是否接受指纹/缓存键变更，并在显式迁移窗口统一默认值及清理无操作字段。 |
| 历史与孤立资产退场 | `scripts/archive_scanner_database.ps1` 调用已退役命令（已在 `scripts/README.md` 标明历史）；`rust/daily_report/tests/fixtures/` 有 7 份未引用夹具；`tests/fixtures/` 下 `scanner_contract/v1`、`scanner_golden`、`pdf_benchmark` 3 组树无活跃引用；主工作区磁盘残留 5 个未跟踪旧目录（`rust/{discovery,office_parser,pdf_extract_bench,report_app,scanner_cli}`）；3 份仅测试使用的历史渲染模板（`personal_daily_*template_v{5,6}.md`）仍参与 `AI_DAILY_REPORT_BUILD`。 | 按 `AGENTS.md` 取得显式退场授权后，先哈希归档再清理，避免影响历史恢复基线。 |
| `rust/parser-inputs.json` 与 `daily_report/build.rs` 对齐 | `parser-inputs.json` 包含测试文件 `scan/tests.rs`、`scan/cache/tests.rs` 且未列入被 `run/personal_scan.rs` 引用的 `run/input.rs`；`daily_report/build.rs` 尚未对齐 `daily_parsers/build.rs` 的重解析点拦截与定长帧哈希。 | 调整会变更解析器与应用构建身份，建议在下一次计划发布包迭代中一并更新。 |
| 分支合并、Windows 发布包构建与计划任务切换 | [done] 2026-12-05 已将 `Aspirin86942/arch-deentropy-20261205` 快进合并回 `main`（`fda6fea1`），构建并验收 `.releases/rust-20261205-arch-deentropy-r3-01`（`verify_windows_release`、`tests/windows_release.ps1` 8/8、`doctor --strict` 通过），完成 `reports.sqlite3` 一致备份与回滚清单采集，原位切换 `AI Daily Report` 与 `AI Daily Report Health` 并通过实机触发、静默健康与只读检索复验；旧版发布包与恢复资料完整保留。 | 如需推送远端或清理旧工作树/旧包，另行按授权执行。 |

---

## 续轮决策

判断一个抽象是否值得保留时，检查移除它后，调用方是否还要分别处理相同的状态、顺序或错误。附件渲染与冻结输入恢复都用这个问题划分责任。[John Ousterhout 的软件设计课程讲义](https://web.stanford.edu/~ouster/cgi-bin/cs190-winter18/lecture.php?topic=modularDesign)

### ADR-007　扫描与补充输入共用实际生效的限制

个人配置在计算指纹前写入生效值，直接扫描入口则在校验原始设置后生成执行配置。两个入口都使用 `scan::config` 的并发和时限规则。显式设置一个工作线程继续有效。文件材料的总字符数归 `types::MAX_FILE_CHARS`，单文件解析的字符数归 `scan::config::MAX_PARSED_FILE_CHARS`。扫描缓存使用同一个单文件值检查字符数并计算最大 UTF-8 字节数。

`personal_notes` 只接收补充目录、目标日期和命令行补充。它按 `MAX_USER_CHARS` 合并去重后的段落，读取文件时另计可选的 UTF-8 字节顺序标记。这样可以在容量边界保留四字节字符，并在解码前拒绝超长文件。复用原扫描配置、报告类型和调用入口足以表达规则，新增通用配额服务会要求调用方额外传入单位和策略。

### ADR-008　报告库拥有可检索表的定义

`store` 统一定义日、周、月报的表名、主键和类型。写入、版本触发器和搜索都使用这份映射。搜索保留索引事务，再从同一个只读报告库事务取版本、统计和正文。更换搜索索引或调整排名不需要修改报告表。九个原有 SQLite 触发器须逐字匹配历史定义，测试固定了它们按名称排序后的摘要。

### ADR-009　冻结输入跟随指定运行恢复

`FrozenPersonalInput` 将数据库里的运行、快照路径、哈希和经过校验的输入绑定在一起。刚保存的输入只有在数据库仍指向它时才能复用。最终计划写进快照并提交数据库后，原材料才可回收。把这段转换放进私有类型后，日报生成与恢复共用同一顺序。旧输入版本、提示词和请求序列化仍由原实现处理。

### ADR-010　共享附件原文保留两套版式语义

两种排版都需要按实际打印顺序记住原文和同文件标题。每份附件独占一个 `MaterialRenderer`，它同时管理查找表、锚点和范围。历史详细版决定引用顺序与可裁减的补充材料。当前限长版决定正文预留空间，并根据冻结模板是否支持引用来打印重复原文。搜索复用原始范围与紧凑范围的格式化方法。两个调用方分别维护索引会再次分散首次引用规则，合并两种排版则会改变历史字节。

### ADR-011　让 PDF 读取器依赖它使用的能力

错误和 PDFium 诊断映射归 `pdf_worker::error`，读取时限检查归 `source`，有效文字分类归 `excerpt`。入口只负责协议和读取器生命周期。首次响应、缓存和回放共用 `PdfNegativeKind` 的损坏和加密分类。缓存还要求原诊断来自解析阶段。这样既能重用相同的判定，也能保留协议与落库验收的不同要求。

### ADR-012　业务入口使用所需输入

健康输出格式和查询类型在共享类型中定义，命令行保留原有公开名称。搜索只消费查询、范围、类别、来源、数量和重建选项。保留清理只借用策略、范围标识、报告库、快照与可选的处理会话。应用负责提供这些资源，清理过程独立执行锁、校验和数据库更新。

### ADR-013　用实际构建和 CLI 约束开发工具

应用构建身份监听源码、模板目录及文件。临时 Cargo 工作区用真实构建脚本增删未引用文件，校验两种构建指纹。Windows 自动检查使用同一对程序、固定 PDFium、完整 Rust 测试和 Python 回归。合成文件通过日常 CLI 生成日报，本机模型替身从该运行的冻结输入读取版本。验收工具分别读取当前和历史扫描缓存的真实列，并逐项检查正文、附件和来源位置。

### ADR-014　按 Rust 语法检查顶层模块

四个编译入口分别从实际模块声明建图，按语法区分条件编译的测试与产品代码，记录依赖的首个源码位置。新顶层模块需要声明所在层。日报使用六层，解析库和 PDF 子进程使用各自的层级。检查包间方向以及包内循环，同层依赖也参与循环检查。测试使用锁文件里已有的语法解析库。显式路径、根定义、具名重导出、直接通配导出、Clap 属性和常用宏有回归样例。初次检查覆盖顶层模块与直接通配导出。

用新检查回看 `b6317659`，可见旧检查漏掉的 PDF 四模块环、`health → cli`、`search → cli` 和 `maintenance → run`。这些依赖均通过迁移调用方解除。旧算法在 `scan/scheduler.rs` 遇到中间的测试属性即停止，基线只计 25 行。新算法在同一提交计为 1,002 行。全库基线因此从 30,073 行校正为 30,979 行，其中也包括其他文件的增减。新上限 31,906 行沿用原定的 927 行余量。度量同时计入注释与空行。

2026-12-05 起，同一套检查也按完整的子模块路径建图。它依据声明、具名导入、块内别名和多级通配导出解析引用，报告循环中每条边的源码位置。宏展开后生成的代码和动态调用仍由编译与行为测试覆盖。本次实测 134 个生产文件共 31,780 行，上限收紧为 31,800 行。

### ADR-015　附件来源压缩仅在区间真正重叠或相邻时合并

`reports::personal::material::compact_ranges_label` 原先只按 `group.start <= prev.end` 合并相邻区间，遇到同一标签和列范围下的部分倒序、不相交来源行（例如先 `[16, 17)`、后 `[4, 5)`）时会吞掉较早行并错误扩展结束边界。现改为双向重叠/相邻条件 `group.start <= prev.end && prev.start <= group.end`，并用 `min(start)` 与 `max(end)` 更新合集。所有单调递增顺序及已发布历史附件保持逐字节不变，同时保留不相交倒序来源行号并正确合并倒序重叠区间。

### ADR-016　搜索解码原文 `&#13;` 实体并触发派生索引 v6→v7 升级

`reports::source_verbatim` 在生成 `<pre><code>...</code></pre>` 时先做 `&` 转义再把 `\r` 编码为 `&#13;`；[`search::attachment`](../../rust/daily_report/src/search/attachment.rs) 此前只解码 `&amp;/&lt;/&gt;`，导致含回车（`\r\n` / `\r`）或字面文字 `&#13;`（编码为 `&amp;#13;`）的引用块无法与原文精确匹配。现先将真实回车实体 `&#13;` 解码为 `\n`，再执行 HTML 转义解码（保留字面 `&amp;#13;` -> `&#13;`），并将 [`search::INDEX_VERSION`](../../rust/daily_report/src/search.rs) 升至 `"7"`，使现有 `report_search.sqlite3` 在下次检索时自动无损重建。

### ADR-017　计划日志写入失败采用独立退出码 `3`

当 `daily --scheduled` 或 `health --scheduled` 已产出业务结果（或报告已写出）但 `append_scheduled_log` 写入失败时，`main.rs` 使用独立退出码 `3` 并向 `stderr` 输出带 `"phase":"scheduled_log"` 的结构化错误；若 `daily --scheduled` 本身失败且日志写入也失败，仍保留原业务错误与退出码 `1`，仅向 `stderr` 额外记录日志错误。`3` 避开 `health` 的业务状态码集合 `{0, 1, 2}`，使 [`scripts/health_notify.ps1`](../../scripts/health_notify.ps1) 在 `warning`（期望退出码 `1`）场景下仍能准确识别 `HEALTH_PROGRAM_FAILED`（`execution_status=failed`，脚本退出码 `4`）并保留原始健康报告。

### ADR-018　统一历史存储维护的计划任务窗口守卫

压缩与去重工具通过 `_historical_artifact_common.py` 的 `check_task_window` 和 `check_cutoff` 核对 `AI Daily Report` 和 `AI Daily Report Health`。它们使用固定的 PowerShell 路径，要求查询错误输出为空、任务状态为 3。查询完成时距下一次触发不超过 300 秒就暂停。去重与回退逐文件复检截止时间。[共享维护实现](../../scripts/_historical_artifact_common.py)

### 本轮待确认（已全部确认解决）

| 事项 | 确认结果与架构决策 |
| --- | --- |
| 附件中的倒序来源范围 | [done] 见 ADR-015；仅在区间双向重叠/相邻时合并，兼容既有递增区间字节。 |
| 搜索具有回车的重复原文 | [done] 见 ADR-016；解码真实 `&#13;` 并保持字面 `&#13;`，`INDEX_VERSION` 升至 `"7"` 自动重建派生索引。 |
| 计划日志写入失败 | [done] 见 ADR-017；业务成功后日志写失败退出 `3`，不掩盖日报失败（`1`）或健康 `warning`（`1`）。 |
| 历史维护的调度窗口 | [done] 见 ADR-018；压缩与去重共用 `check_task_window` / `check_cutoff` 单一实现并逐文件复检。 |

### 上一轮决策

本文档记录分支 `refactor/arch-deentropy-20261129` 中的关键架构收敛决策及 Deletion Test 依据。

## ADR-001：消除 `daily_parsers` 中的 `contract <-> settings` 双向环

- **背景**：`rust/daily_parsers/src/settings/mod.rs` 重导出 `crate::contract::SourceGuardKind`，而 `contract/mod.rs` 依赖 `settings` 中的校验原语与解析配置结构，构成 2 模块 SCC。
- **决策**：将 `SourceGuardKind` 定义迁移至 `settings/mod.rs`（作为扫描源校验基础枚举），在 `contract/mod.rs` 中保留 `pub use crate::settings::SourceGuardKind;`。
- **Deletion Test**：移除 `settings -> contract` 这条仅服务重导出的反向边后，`contract`、`office`、`text`、`pdf_wire` 对 `settings` 形成单向 DAG，消除循环依赖且零外部签名破坏。
- **兼容影响**：`daily_parsers::contract::SourceGuardKind` 与 `daily_parsers::settings::SourceGuardKind` 均保持可用；同步通过 `tests/test_parser_content_identity.py` 验证构建身份。

## ADR-002：提取 Layer-0 `infra` 叶模块并收口 `types` 系统常量

- **背景**：`snapshots`、`store::locking`、`maintenance::files`、`operations::display_path`、`processing_cache::normalized`、`reports::data::sha256`、`health::quick_check_yielding` 等通用基础设施分散在各业务模块中，引发了 `daily_report` 12 模块互锁成环，且同一语义存在 2–5 份平行实现。
- **决策**：建立严格零内部依赖（仅允许 `crate::ReportError` 与外部 crate）的 `daily_report::infra`（`fs`、`json`、`locking`、`sqlite`）；将通用系统标识/时区/数据库文件名/配额常量收敛到 `types.rs`，在 `AppConfig` 提供 `reports_db_path()` 等规范路径访问器，并删除 `maintenance/files.rs`。
- **兼容边界**：`snapshots.rs` 为外部集成测试保留轻量 `pub use`。2026-12-05，锁的集成测试全部迁至 `infra::locking::ReportLock`，原 `store/locking.rs` 转发文件已移除。`scripts/health_notify.ps1` 依赖 `logs/.health-publish.lock` 的 OS `File::try_lock()` 共享模型，因此 `.health-publish.lock` 不迁入 `ReportLock`。

## ADR-003：打破 `daily_report` 剩余模块环（12 模块 SCC -> 0 环）

- **背景**：提取 `infra` 后，仍有三条环边阻碍严格分层：`processing_cache -> config`、`reports <-> evidence`、`reports <-> model`（其中 `model/contracts.rs` 仅 5 行）。
- **决策**：
  1. `ProcessingSession::acquire` 直接接收 `data_dir: &Path`（迁移唯一调用方 `run.rs` 与测试 `personal_pipeline.rs`），彻底切断 `processing_cache` 对 `config` 的依赖。
  2. 将 `EvidenceRef` 数据结构从 `evidence.rs` 移入 `reports/data.rs`（`evidence.rs` 保留公开 `pub use` 给外部测试），消除 `reports -> evidence`。
  3. 删除 5 行的浅层文件 `model/contracts.rs`，将其常量/错误辅助收口入 `model/mod.rs`，在 `reports/period.rs` 使用局部辅助消除 `reports -> model`。
- **Deletion Test**：删除 `model/contracts.rs` 与 `processing_cache -> config` 转发依赖后，复杂性并未扩散到调用方，反而使每一层的构建测试均可独立于上层存在。

## ADR-004：在 `store::queries` 收口 `reports.sqlite3` 元数据键与只读查询

- **背景**：`health.rs`、`personal_recovery.rs`、`operations.rs` 与 `maintenance/retention.rs` 各自直接对 `reports.sqlite3` 书写原始 SQL 与 `personal_run:` / `personal_calls:` / `personal_summary:` 字符串键；其中“已发布有效个人日报”的 JSON 判定 SQL 谓词在 `health.rs` 内重复出现两次。
- **决策**：在 `store/queries.rs` 与 `store/personal.rs` 建立唯一的元数据键常量与只读查询函数（参数接收调用方的 `&Connection` 或只读事务），保持连接与事务边界清晰的同时实现 Single Source of Truth 与 Locality of Change。

## ADR-005：按业务职责重构 `operations`、`config` 与超长流程函数

- **背景**：`operations.rs`（477 行）混杂 Windows 任务 XML 计划、环境/模型自检 `doctor`、定时 JSONL 日志、`display_path` 四类职责；`config.rs`（753 行）混杂配置结构、多源 YAML/ENV 合并加载与校验指纹；`model/mod.rs::execute_frozen`（166 行）、`maintenance/retention.rs::cleanup`（241 行）与 `health.rs::check`（175 行）存在过深嵌套与长流程耦合。
- **决策**：
  - 将 `operations.rs` 拆为 `operations/{mod.rs, task_plan.rs, doctor.rs, scheduled_log.rs, rollback.rs, personal_log.rs}`，仅在明确边界拆分，不引入浅转发层；
  - 将 `config.rs` 的加载与校验/指纹拆入 `config/{load.rs, validate.rs}` 并更新 `rust/parser-inputs.json` 保证 `PARSER_CONTENT_IDENTITY` 完整覆盖；
  - 将 `execute_frozen`、`cleanup`、`health::check` 抽分为清晰的私有阶段方法，并将处理缓存字节遍历收敛为 `processing_cache::measure_directory_bounded` 单一实现；
  - 核查 `ReportError::retryable()` 列表并明确标注各状态码来源（`MODEL_TIMEOUT` 等由 `TransportFailure::code()` 动态产生而非字面量 `ReportError::new`）。

## ADR-006：可执行的架构契约测试与 CI 门禁

- **决策**：在 `rust/daily_report/tests/architecture_contracts.rs` 中将模块无环检查（Tarjan SCC）、分层方向约束、Single Source of Truth（`FixedOffset::east_opt`、verbatim 前缀、DB 文件名、`personal_*:` 键、裸 `open_with_flags` 禁用）与非测试代码行数上限固化为 `cargo test --workspace --locked` 的自动门禁，并补充 `.github/workflows/rust-gates.yml`。

---

## 待确认事项（Deferred / Product Decision Required）

以下事项涉及部署决策或历史基线清理，在本隔离治理分支中仅登记、不擅自执行：

1. **合并与新发布包部署**：[done] `refactor/arch-deentropy-20261129` 已快进合并回 `main`（`c90302d0`），并完成 `.releases/rust-20261129-arch-deentropy-01` 构建、严格自检、计划任务切换、实跑健康核验与远端推送准备。
2. **历史离线脚本与基准产物退场**：[done] 经确认授权，`scripts/pdf_benchmark/`（9 个文件）已按原相对路径打包并校验 SHA-256 归档至 `.artifacts/pdf-benchmark-retirement-20261129/pdf-benchmark-scripts.zip`（索引 `archived.json`）后从工作树移除；`tests/fixtures/pdf_benchmark/` 与 `rust/pdf_extract_bench/` 按基线规则保留。
3. **本周周报草稿（`2026-11-23_2026-11-29`）**：CLI `weekly` 命令已按 `AGENTS.md` 永久退役，`data/weekly_drafts/` 无代码引用；目前 Phase 1 已补齐 `2026-11-25..27` 日报，如需生成本周 `2026-11-23_2026-11-29` 周报审核稿，可结合本周已发布的 `23`–`27` 日报按周会工作流单独触发。
4. **`config` 中的历史兼容字段**：`ReportProfile::Evidence`、`ArchiveSettings` 与 `matches_personal_fingerprint` 仍为历史 `report_runs` 冻结回放所必需，保持只读保留直至明确放弃历史库回放支持。
