# PostgreSQL 容量与回收

适用于 bit-api 专用 PostgreSQL 16+ 集群，默认 WAL 段为 16 MiB。这些参数影响整个集群。共享库、托管库和自定义段大小的实例需结合原有策略核算。网关升级不会修改数据库服务的配置或权限。

## WAL 和查询临时文件

1. 从目标集群核对 `SHOW config_file`、`SHOW data_directory` 和 `SHOW wal_segment_size`。检查现有归档、复制和维护作业的峰值，确认数据、WAL 和临时表空间各自的余量。
2. 把 [bit-api-storage.conf](bit-api-storage.conf) 放在主配置同目录，在主配置加入 `include 'bit-api-storage.conf'`。如果已由 `include_dir` 加载，只放一份。检查 `pg_file_settings` 中的错误，按原运维流程重载配置，重新连接核对生效值。
3. [检查点](https://www.postgresql.org/docs/16/runtime-config-wal.html#RUNTIME-CONFIG-WAL-CHECKPOINTS)按 5 分钟或 1 GiB WAL 软阈值触发。PostgreSQL 自动回收、复用不再需要的段，保留至少 80 MiB 的复用目标。每个后端的排序、哈希等[查询临时文件](https://www.postgresql.org/docs/16/runtime-config-resource.html#RUNTIME-CONFIG-RESOURCE-DISK)上限 1 GiB，超额会中止相关事务，临时文件随操作结束释放。并行进程分别计量，显式临时表另计。大型导入、建索引前先按实测峰值调整。

用数据库管理员连接检查。应用能读取 `pg_catalog.pg_ls_waldir()` 时，还可在管理后台查看 [WAL 用量与准入阈值](../../docs/operations.md#存储容量与清理)。

```sql
SELECT sourcefile, sourceline, name, error FROM pg_file_settings WHERE error IS NOT NULL;
SELECT name, current_setting(name), source, pending_restart FROM pg_settings
 WHERE name IN ('min_wal_size','max_wal_size','checkpoint_timeout','temp_file_limit',
                'archive_mode','wal_keep_size','max_slot_wal_keep_size');
SELECT pg_size_pretty(sum(size)) FROM pg_catalog.pg_ls_waldir();
SELECT slot_name, active, restart_lsn, wal_status FROM pg_replication_slots;
SELECT archived_count, last_archived_time, failed_count, last_failed_time FROM pg_stat_archiver;
```

写入峰值、归档失败和落后的[复制槽](https://www.postgresql.org/docs/16/runtime-config-replication.html#RUNTIME-CONFIG-REPLICATION-SENDER)都可能让占用超过软阈值。持续增长时优先恢复归档或复制、扩容，按原恢复窗口保留外部归档。模板保留原复制槽和归档配置。勿手删 `pg_wal`、强制缩短复制保留或给恢复所需的文件设置硬配额。

## 慢查询与锁等待

应用记录单次数据库操作中累计等待驱动达到 250 毫秒的请求，也记录较短的锁超时、死锁、序列化冲突和语句取消。按时间与 `backend_pid` 对照 PostgreSQL 日志。用 `site` 找到部署版本的文件和行号，`op` 区分 `shared_business`、`exclusive_write`、`wallet`、`payer_rows` 及普通查询。这里的 `elapsed_ms` 包含排队、锁等待和读取结果的时间，不能当作 CPU 时间。应用的计时日志不输出 SQL 或绑定参数。

需要保留阻塞者记录时，可在专用测试集群验证以下配置，再按站点的日志授权和容量策略决定是否启用。保持 `deadlock_timeout` 小于应用的 5 秒锁等待上限。数据库日志可能包含语句文本和字面量，应限制访问和留存。应用升级不修改集群配置。

```conf
log_lock_waits = on
log_parameter_max_length = 0
log_parameter_max_length_on_error = 0
```

遇到 `sqlstate=55P03`，在对应进程超时前查找 `still waiting` 和 `Process holding the lock`，再按阻塞进程号查同一时段。区分业务咨询锁 `(186699102,1)` 和用户行或事务锁。只看到等待方的超时记录时，不能据此认定持锁 SQL。

## 可选的独立文件日志

已通过容器或系统服务收集并轮转 PostgreSQL 日志的站点保留原链路。仅当独立实例需要[文件收集器](https://www.postgresql.org/docs/16/runtime-config-logging.html#RUNTIME-CONFIG-LOGGING-WHERE)时，采用下列整套配置。它将日志目标设为 `stderr`，原有 syslog、CSV、JSON 消费方需先完成适配。旧目录不会被清理。

1. 以同样方式引入 [bit-api-file-logs.conf](bit-api-file-logs.conf)，确保数据目录下的 `bit-api-logs` 专用、归 `postgres` 所有。开启 `logging_collector` 需在维护窗口重启数据库服务。用 `SELECT pg_current_logfile('stderr')` 核对路径形如 `bit-api-logs/bit-api-20261227-040000.log`。
2. 在数据库宿主机的本目录下，以 root 安装 [清理脚本](retain-logs.sh) 和 [systemd 定时器](bit-api-pg-logs@.timer)。示例假定 Linux、Bash、GNU 工具、flock 和系统账号 `postgres`。将数据目录替换为上面核实的绝对路径。

```sh
PGDATA=/var/lib/postgresql/16/main
install -m 0755 retain-logs.sh /usr/local/sbin/bit-api-pg-retain-logs
install -m 0644 bit-api-pg-logs@.service bit-api-pg-logs@.timer /etc/systemd/system/
timer=$(systemd-escape --path --template=bit-api-pg-logs@.timer "$PGDATA")
systemctl daemon-reload
systemctl enable --now "$timer"
systemctl list-timers "$timer"
```

PostgreSQL 每天或达到 16 MiB 时轮转。定时器约每分钟检查一次，按修改时间先清除超过 7 天的旧档，再从最早的旧档开始回收至总计 256 MiB 以内。只处理符合本模板命名且属于运行账号的普通单链接文件，跳过当前文件和最近一分钟修改的文件。轮转期间或高峰写入可短时超过预算。检查最近一次执行用 `journalctl -u "${timer%.timer}.service"`。切换到其他收集方式后用 `systemctl disable --now "$timer"` 停用对应实例。
