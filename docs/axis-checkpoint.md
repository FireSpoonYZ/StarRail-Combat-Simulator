# 4.8 原生活局存档

`axis::session::Session::save_checkpoint(path, identity)` 保存当前活局；另一个进程用相同的 `BattleInput`、数据和引擎重新 `prepare`，调用 `Session::load_checkpoint(&prepared, path, identity)` 后直接 `advance`、`submit`、`resolve_random` 或 `fork`。不需要先前进程、输入文件或旁路日志。读取不会开局、重放前缀、消耗任务或抽取随机数。`task_count()` 是已执行任务数，不是预算。

活局包括入口、严格宿主和 VM 的待执行栈、调度、资源、修饰器、伤害与波次、控制与随机历史、未决候选、回执以及已锁存的结果或缺口。仅重绑只读编译资源、模式规则与准备配置；不保存地址缓存。档内含完整轨迹，不适合作为脱敏数据公开。

- `identity` 由调用方独立计算，必须是引擎可执行文件和数据的 SHA-256（64 位十六进制，排轴器使用 `study` 指纹）。不能使用从待校验文件读出的值充当可信身份。内核另绑定包版本、配置和编译资源布局。不承诺跨引擎、跨数据或跨格式版本兼容。
- 当前格式 `HSR480\0\x01`，80 字节头含身份绑定、正文长度和 SHA-256。正文 CBOR（`ciborium` 0.2.2），保留复合键、浮点、可空字段；单档正文至多 128 MiB，单容器至多 2²⁰ 项，嵌套深度上限 128。读写失败返回错误；同目录临时文件落盘后才替换旧档。摘要用于检错，并非签名，勿加载不可信来源的自制档。

验证：设置 `HSR_AXIS_DATA` 指向 `target/tbg-480`，运行 `cargo test --locked --offline -p hsr_kernel --lib checkpoint -- --include-ignored --nocapture --test-threads=1`。默认采用仓内轴；可选设 `HSR_AXIS_FEEDBACK` 为 `engine-feedback-480` 目录，附测第 386 抽 Retarget 实录，显式指定但缺件会失败。冷读测试先退出写进程、只搬移 `.ckpt` 并删除原目录，再让读进程从刻意禁止新开局的准备对象恢复，比较完整轨迹、快照和边界摘要。
