# UUID 主键与时钟回拨开源调研

调研日期为 2026 年 11 月 27 日。

系统统一用 Rust `uuid` 库的 `Uuid::now_v7()` 生成主键，ID 在写库前产生，供幂等回执、Outbox 事件和重试复用。本文回答两个问题：UUIDv7 在当前设计里是否够用；开源项目一般怎么处理时钟回拨。

UUIDv7 适合本项目。业务顺序和同步进度由各流程单独记录，因此各副本可独立发号，重启时无需恢复计数器或注册节点号。递增顺序只在同一进程内成立。独立生成的 UUID 重复的概率极低，数据库在每个主键约束的范围内拦截重复键。

## 源码与取舍

| 项目与核对版本 | 核实的行为（L2） | 本项目的取舍 |
| --- | --- | --- |
| uuid-rs/uuid v1.29.3，`266c044a`，Apache-2.0 或 MIT | `ContextV7` 的时间戳取观测值与上次值中的较大者；只有观测毫秒前进才重新播种 42 位计数器，否则计数器加一，溢出后才把逻辑时间推进 1 毫秒。`now_v7()` 使用 `Mutex<ContextV7>` 共享上下文，同进程内（含多线程）严格递增；重启后上下文重置。<br>[回拨处理](https://github.com/uuid-rs/uuid/blob/266c044a9cd9845de011251525f45a6bee341774/src/timestamp.rs#L965-L975) · [共享上下文](https://github.com/uuid-rs/uuid/blob/266c044a9cd9845de011251525f45a6bee341774/src/timestamp.rs#L1090) · [now_v7](https://github.com/uuid-rs/uuid/blob/266c044a9cd9845de011251525f45a6bee341774/src/v7.rs#L17-L22) | 直接采用 `now_v7()`，只开 `v7` 和 `std`（`v7 = ["rng"]`，会带上随机源）。重启时重新初始化计数器。即使时钟正常，若新旧进程在同一毫秒发号，新进程生成的 ID 也可能更小。 |
| postgres/postgres REL_18_STABLE，`746a89de`，PostgreSQL License | `uuidv7()` 的 `get_real_time_ns_ascending` 用每后端 `static previous_ns` 强制最小步进，即使时钟回拨也保证同一后端内递增；亚毫秒精度按 RFC Method 3 放进 `rand_a`，其余位取强随机数。<br>[时间推进](https://github.com/postgres/postgres/blob/746a89deb3f80985b8cfd2a7db1a3307182da958/src/backend/utils/adt/uuid.c#L568-L604) · [生成函数](https://github.com/postgres/postgres/blob/746a89deb3f80985b8cfd2a7db1a3307182da958/src/backend/utils/adt/uuid.c#L622-L670) · [入口](https://github.com/postgres/postgres/blob/746a89deb3f80985b8cfd2a7db1a3307182da958/src/backend/utils/adt/uuid.c#L676-L681) | 不采用数据库生成：本项目要在写库前拿到 ID，而且它只保证单后端单调。将来若整体迁移到 PG18，可作备选，但要同时改 ID 获取链路和幂等回执的写入顺序 |
| sony/sonyflake `f167a9d5`，MIT；bwmarrin/snowflake `bc74ab28`，BSD-3-Clause | sonyflake 在序列耗尽后把逻辑时间加一并 `sleep` 到墙钟追上；bwmarrin 用 Go 单调时钟读数算 elapsed，同一毫秒步进耗尽后自旋等待。<br>[sonyflake](https://github.com/sony/sonyflake/blob/f167a9d53145b661d05ac28b5702b6f29ea9c502/sonyflake.go#L114-L136) · [bwmarrin](https://github.com/bwmarrin/snowflake/blob/bc74ab286f15f6c73896cb40ad39c502263c7af3/snowflake.go#L128-L160) | 不采用：两者都要分配节点号，回拨期间靠等待压制吞吐，不适合过账热路径；本项目也不需要 64 位 ID 来省索引空间 |
| dylanhart/ulid-rs `6018cb8d`，MIT；oklog/ulid `75921a73`，Apache-2.0 | 同为 ULID 格式但政策不同：Rust 实现在时间没有前进时对上一条执行 `increment()`；Go 实现只对同一毫秒递增熵，回拨时重新取随机熵，会生成更小的 ULID。<br>[ulid-rs](https://github.com/dylanhart/ulid-rs/blob/6018cb8d158a74092d386b529a1402ef0ae919e5/src/generator.rs#L138-L156) · [oklog](https://github.com/oklog/ulid/blob/75921a7395850ea47ed4dfd832184a5a294c8fde/ulid.go#L622-L633) | 不换格式。它说明回拨政策由实现决定，与 UUID/ULID 格式无关；当前实现已经采用第一种思路 |
| dotnet/runtime `ab35cfe2`，MIT | `Guid.CreateVersion7()` 直接用 `UtcNow` 和随机位，没有计数器或进程状态，因此不处理回拨，也不保证高频调用下的顺序。<br>[源码](https://github.com/dotnet/runtime/blob/ab35cfe23851a889a05179f9637cab4b56571dc9/src/libraries/System.Private.CoreLib/src/System/Guid.cs#L298-L345) | 随机位让独立生成的 ID 极少重复。项目按业务时间、序号或版本判断先后。 |

RFC 9562（L1）说明了生成器如何在本地维持顺序，以及多个节点如何独立生成 UUID。没有共享协调机制时，全局唯一性是概率意义上的。[§6.2 单调性与计数器](https://www.rfc-editor.org/rfc/rfc9562.html#section-6.2) · [§6.4 分布式生成](https://www.rfc-editor.org/rfc/rfc9562.html#section-6.4) · [§6.8 全局与局部唯一性](https://www.rfc-editor.org/rfc/rfc9562.html#section-6.8)

以上项目只用于核对行为，没有复制代码；许可证已随行标注。本次没有新增任何生产依赖。

**调研范围**：按 `uuidv7`、`Uuid::now_v7`、`clock rollback`、`ULID monotonic`、`Snowflake clock backwards` 等关键词在 GitHub 上定位实现，再用 `git ls-remote` 和固定 commit 的原始文件读取源码与测试；当前环境没有 GitHub CLI，未使用代码搜索接口。候选只保留仍在维护、有源码可核对的实现；PostgreSQL 和 .NET 只读源码，没有在本机运行。

## 本项目的最小验证（L3）

环境为 rustc/cargo 1.98.1，`uuid = "=1.29.3"`，`default-features = false, features = ["v7", "std"]`。验证工程建在临时目录，跑完即弃，没有并入仓库。

| 验证场景 | 实测结果 |
| --- | --- |
| 同一进程内依次喂入 1000 秒、999 秒、998.9995 秒（模拟回拨 1 秒再回拨 0.5 毫秒） | 三个 UUID 严格递增；三者的内嵌时间都停在 `1000000.000000000`，即回拨前的时间，说明顺序由计数器维持 |
| 新建 context 后喂入 999 秒（模拟回拨窗口内重启或另一个副本） | 生成的 UUID 小于回拨前那条，跨进程排序确实会破 |
| 同一毫秒连续生成 20 万个 | 严格递增，没有重复 |
| 真实调用 `now_v7()` 2001 次 | 严格递增、无重复 |
| 8 个线程各调用 2000 次 `now_v7()` | 16,000 个全部唯一，共享上下文的互斥生效 |

多节点真实时钟注入没有在本地做，安排在集成阶段按[上线前演练](分布式部署与运行.md#上线前演练)执行。

## 边界推演

- **节点回拨后继续过账**：进程内时间戳停在回拨前，计数器继续加一，`posting_id` 和 `outbox.event_id` 仍递增；内嵌时间暂时领先墙上时钟，不能当业务时间用。
- **回拨窗口内重启**：新进程从回拨后的时钟起算，新 ID 可能小于重启前最后一个 ID。重试和 Outbox 去重仍沿用原 ID，报表仍按 `business_date` 重算。
- **多副本并发**：各副本在同一毫秒发号时，ID 的时间前缀相同，在同一索引前缀下通常写入相近位置。两个 ID 的大小无法说明哪个副本先发号。随机位使碰撞概率极低。
- **误把 `id` 当增量游标**：会漏掉“先分配小 ID、后提交”的记录。这属于把唯一标识当提交序使用，应改用 Outbox/Inbox 事件 ID、消费进度或 CDC。

## 这些结论落到了哪些文档

- 五份表结构的 UUID 条目：说明进程内单调的机制、跨进程边界和内嵌时间偏差。
- [分布式部署与运行](分布式部署与运行.md#时钟监控与故障恢复)：回拨处置与跨重启演练。
- [README](../../README.md)：调研索引。

## 复核触发条件

- 出现跨节点用 ID 排序、分页或增量的需求；
- 迁移到 PostgreSQL 18 及以上并考虑改用数据库生成 ID；
- 16 字节主键和复合索引成为存储或索引瓶颈（届时再评估 64 位 Snowflake 类 ID，代价是节点号分配和回拨处理）；
- `uuid` 库升级大版本，`ContextV7` 的时间推进策略可能变化。
