# 插件目录硬配额

在 Linux 宿主机用 [XFS 项目配额](https://man7.org/linux/man-pages/man8/xfs_quota.8.html)限制一个站点的 `<BITAPI_DB>.magpie`。目录内已安装包、旧版本、安装暂存、插件账号资料和指纹服务共用同一份额度。目录之外的主库、日志、备份及使用同一系统账号的其他进程不计入此项目。

默认硬限 **4096 MiB、262144 个 inode**。上限应高于应用的 `BITAPI_PLUGIN_MAX_BYTES` 与插件卷预留量之和，并留出文件系统和小文件分配开销。预留量默认沿用 `BITAPI_DISK_RESERVE_BYTES`。仅在插件使用独立持久卷时单独配置 `BITAPI_PLUGIN_DISK_RESERVE_BYTES`，同时要求应用和备份依赖挂载成功，避免挂载失败后写入原目录。先核对现有占用。硬限触发后内核会拒绝新的空间分配，可能导致插件写入失败。应用负责提前限制插件操作并回收自有临时文件。配额工具不会删除或移动用户资料，也不会放宽现有配额。

## 在宿主机配置

1. 需要 Node.js 24.2 及以上的 24.x、`xfsprogs`、`e2fsprogs` 的 `lsattr -pd` 和 `util-linux` 的 `flock`。目标须在已启用 `prjquota` 记账和强制执行的 XFS 卷上。工具不修改挂载、项目登记文件或服务权限。其他文件系统需在存储层为该目录分配有容量上限的持久卷，保留既有数据，避免空卷覆盖原文件。
2. 使用有权管理该卷项目配额的运维账号，指定已有的原始绝对目录和一个专用、未被占用的数字项目编号（1 到 65535）。默认 systemd 示例为 `/opt/bit-api/data/bitapi.db.magpie`。Compose 使用 **宿主机** 的 `./data/bitapi.db.magpie` 对应绝对路径。容器通过现有绑定挂载共享该限制。目录路径只接受英文字母、数字、下划线、点、短横线和斜杠。
3. 先用 `check` 核对。安排在停止该目录写入的维护窗口执行 `apply`，期间不要并行改挂载、分配项目编号、恢复文件或安装插件。以下示例使用项目编号 `41001`。最后两项是可选的 MiB 与 inode 上限。

```sh
node deploy/plugins/quota.mjs check /opt/bit-api/data/bitapi.db.magpie 41001 4096 262144
node deploy/plugins/quota.mjs apply /opt/bit-api/data/bitapi.db.magpie 41001 4096 262144
node deploy/plugins/quota.mjs check /opt/bit-api/data/bitapi.db.magpie 41001 4096 262144
```

`check` 只读，退出码 2 表示可应用，0 表示已核实目录继承、归属和硬限额，1 表示冲突、已达上限或检查失败。输出的 `bytes` 是该树已分配空间的估算值，`count` 包括目录和链接。再次执行相同的 `apply` 会回读复核，已生效时跳过修改。换卷、覆盖恢复或重建目录后重新核对。

工具拒绝嵌套挂载、外部符号链接、硬链接、已有其他项目归属和冲突限额。安装依赖的内部符号链接按 XFS 原生项目工具的规则跳过，既有链接本身可能仍计入原项目，目标文件正常计入预算。应用分两步完成，先设置项目归属与目录继承，再设硬限。中断后保持静止，先以原参数运行 `check`，若返回 2 再以相同参数完成应用。不要对其他项目编号尝试覆盖。

离线验证使用 `node --test deploy/plugins/quota.test.mjs` 模拟配额工具和已有插件文件。实际主机以最后一次 `check` 返回 `"active":true` 和退出码 0 为准。
