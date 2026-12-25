<div align="center">

<img src="assets/brand/wodenbase-logo.svg" alt="采用 WB 字母与眼形数据库圆柱造型的 wodenbase 标志" width="320" height="279">

# wodenbase

**面向 HTAP 和 AI 智能体的高性能 MySQL 兼容数据库**

一份业务数据，同时支持事务处理、实时分析与 AI 检索。

[官网](https://wodenbase.com) · [English](README.md) · [简体中文](readme_cn.md)

<p>
  <a href="https://discord.gg/9GQBxkDRr" target="_blank" rel="noopener noreferrer"><img src="assets/community/discord.svg" alt="加入 wodenbase Discord 社区" width="224" height="40"></a>
  &nbsp;
  <a href="https://docs.qq.com/doc/DZEtOQVdIVXJsVU10" target="_blank" rel="noopener noreferrer"><img src="assets/community/wechat-zh.svg" alt="查看二维码，扫码加入 wodenbase 微信群" width="224" height="40"></a>
</p>

[下载与快速开始](#快速开始) · [为什么选择 wodenbase](docs/why-wodenbase.md) · [性能评测](#性能评测) · [测试验证](#测试验证) · [为 AI 智能体而构建](#为-ai-智能体而构建) · [MySQL 兼容性](#mysql-兼容性) · [文档](docs/README.md)

</div>

---

wodenbase 是用 Rust 构建的通用关系型数据库，旨在成为 **MySQL 的最佳替代与升级选择**。
wodenbase 兼容 MySQL 经典协议和常用 SQL，让**大部分应用无需改代码即可迁移**。
你可以沿用熟悉的驱动和查询，逐步引入 PostgreSQL 风格的 `RETURNING`、序列、部分索引，以及原生向量检索。

| 为什么选择 wodenbase | 从这里开始 |
| --- | --- |
| **兼容 MySQL** | 使用 [Java、Python、Go、C++ 或 Rust](examples/README.md) 接入，通过熟悉的工具和 [ROW/FULL binlog 复制](docs/mysql-migration.md)分阶段迁移。 |
| **高性能 HTAP** | [写入订单，实时统计各地区销售排名](#连接并尝试-sql)。并行查询、向量化执行和[自动 Zone Maps](docs/zone-maps.md) 让你直接分析在线业务表。 |
| **为 AI 智能体而构建** | [根据实时库存推荐商品](docs/why-wodenbase.md#try-a-stock-aware-recommendation)，用[一条 SQL](examples/graph-rag/fused.sql) 融合关键词、向量和图检索，再通过 [MCP](docs/mcp.md) 接入智能体。 |

**实测亮点** · [16 vCPU 每秒约 133 万次点查](#点查询吞吐量) · [22 条 TPC-H 衍生查询加速 23.83 倍](#mysql-性能对比) · [32 GiB 内存限制下向量检索吞吐量达 pgvector 的 2.39 倍](#向量检索)

**[下载 wodenbase 1.1.5](#快速开始)** · 2026 年 12 月 24 日发布 · [发布说明与升级检查](docs/release-notes-1.1.5.md) · [Docker](#docker) · [源码构建](#从源码构建)

## 快速开始

下载 [wodenbase 1.1.5](https://github.com/yzsind/wodenbase/releases/tag/v1.1.5)。发布包包含 `wodenbase`、`wodenbase-cli`、`wodenbase-backup` 和许可材料。Linux 包包含 systemd 安装脚本，Windows 包包含原生服务安装脚本。请使用 `SHA256SUMS` 校验下载文件。

GitHub 与中国加速下载地址提供相同文件。

| 平台或文件 | GitHub | 中国加速下载 |
| --- | --- | --- |
| macOS Apple Silicon | [下载](https://github.com/yzsind/wodenbase/releases/download/v1.1.5/wodenbase-1.1.5-macos-arm64.tar.gz) | [下载](https://yzsind-mydb.oss-cn-hangzhou.aliyuncs.com/release/v1.1.5/wodenbase-1.1.5-macos-arm64.tar.gz) |
| Linux x86_64 (glibc 2.17+) | [下载](https://github.com/yzsind/wodenbase/releases/download/v1.1.5/wodenbase-1.1.5-linux-x86_64.tar.gz) | [下载](https://yzsind-mydb.oss-cn-hangzhou.aliyuncs.com/release/v1.1.5/wodenbase-1.1.5-linux-x86_64.tar.gz) |
| Linux ARM64 (glibc 2.17+) | [下载](https://github.com/yzsind/wodenbase/releases/download/v1.1.5/wodenbase-1.1.5-linux-arm64.tar.gz) | [下载](https://yzsind-mydb.oss-cn-hangzhou.aliyuncs.com/release/v1.1.5/wodenbase-1.1.5-linux-arm64.tar.gz) |
| Windows x64 | [下载](https://github.com/yzsind/wodenbase/releases/download/v1.1.5/wodenbase-1.1.5-windows-x86_64.zip) | [下载](https://yzsind-mydb.oss-cn-hangzhou.aliyuncs.com/release/v1.1.5/wodenbase-1.1.5-windows-x86_64.zip) |
| 构建信息 | [下载](https://github.com/yzsind/wodenbase/releases/download/v1.1.5/wodenbase-1.1.5-build-info.json) | [下载](https://yzsind-mydb.oss-cn-hangzhou.aliyuncs.com/release/v1.1.5/wodenbase-1.1.5-build-info.json) |
| SHA-256 校验和 | [下载](https://github.com/yzsind/wodenbase/releases/download/v1.1.5/SHA256SUMS) | [下载](https://yzsind-mydb.oss-cn-hangzhou.aliyuncs.com/release/v1.1.5/SHA256SUMS) |

### 运行下载的二进制程序

解压发布包，在可执行文件所在目录打开终端。macOS 或 Linux 上使用以下命令启动：

```bash
./wodenbase --data-dir ./data --port 8738
```

Windows 上在 PowerShell 中运行对应命令：

```powershell
.\wodenbase.exe --data-dir ./data --port 8738
```

wodenbase 默认监听 `0.0.0.0:8738`（所有 IPv4 网络接口）。以上命令将数据存放在 `./data`。请保持终端打开。

### 连接并尝试 SQL

在另一个终端进入解压目录。macOS 或 Linux 用户可直接运行随包提供的客户端。

```bash
./wodenbase-cli --no-config -h127.0.0.1 -P8738 -uroot -p test
```

Windows 用户在 PowerShell 中运行以下命令。

```powershell
.\wodenbase-cli.exe --no-config -h127.0.0.1 -P8738 -uroot -p test
```

已安装 MySQL 8.0 客户端的用户也可以使用以下命令连接。

```bash
mysql -h127.0.0.1 -P8738 -uroot -p test
```

新的数据目录会创建 `test` 数据库和仅允许本机回环连接的 `root@localhost` 账户。
提示输入密码时，输入 `root` 或首次启动前通过 `WB_ROOT_PASSWORD` 设置的密码。
该变量不会更改已有账户的密码。忘记密码时参见[密码恢复](docs/password-recovery.md)，
开放远程访问前请阅读[安全部署指南](docs/security-deployment.md)。

在新建的 `test` 数据库中写入三笔订单，再按销售额给各地区排名。

```sql
CREATE TABLE orders (
    id BIGINT PRIMARY KEY,
    region VARCHAR(32),
    amount DECIMAL(12, 2)
);

INSERT INTO orders VALUES
    (1, 'east', 120.00),
    (2, 'south', 80.00),
    (3, 'east', 180.00)
RETURNING id;

SELECT region,
       SUM(amount) AS revenue,
       DENSE_RANK() OVER (ORDER BY SUM(amount) DESC) AS revenue_rank
FROM orders
GROUP BY region
ORDER BY revenue_rank, region;
```

`RETURNING` 直接返回三个订单 ID，无需再发起查询。报表直接读取刚写入的订单。

| region | revenue | revenue_rank |
| --- | ---: | ---: |
| east | 300.00 | 1 |
| south | 80.00 | 2 |

接下来可以[试用向量检索](#尝试向量检索和-returning)，无需配置模型服务，也可以[运行客户端示例](examples/README.md)。
要停止本地服务，请退出客户端，再在服务器终端按 Ctrl+C。

### 从源码构建

通过 rustup 安装 Rust，并准备原生 C/C++ 工具链、Perl 和 MySQL 8.0 客户端。
Cargo 使用仓库 `rust-toolchain.toml` 固定的 Rust 1.95.0；以下 shell 命令适用于 macOS 和 Linux。
各平台要求见[源码构建环境](docs/hardware-and-os-requirements.md#build-toolchain-building-from-source)。

```bash
git clone --branch v1.1.5 https://github.com/yzsind/wodenbase.git wodenbase
cd wodenbase
cargo build --release --locked --bin wodenbase

WB_DATA_DIR=/tmp/wodenbase/data \
  ./target/release/wodenbase --port 8738
```

在另一个终端使用 [MySQL 客户端连接](#连接并尝试-sql)。如需生成本机发布包，可使用 `scripts/package_release.py`。

### Windows 服务

在解压目录中以管理员身份打开 64 位 PowerShell，安装原生 Windows 服务。

```powershell
.\install-windows-service.ps1
```

脚本会为实例创建独立的虚拟账户和数据目录。检查私有配置并读取初始密码后，执行 `Start-Service wodenbase`。
开机自启、自定义实例和卸载步骤见 [Windows 服务指南](docs/windows-service.md)。

### Linux systemd 服务

Linux 发布包包含 Bash 安装脚本，无需 Rust 工具链即可将包内的二进制程序安装为服务：

```bash
sudo bash ./install-systemd.sh
```

脚本创建专用服务账户、含随机初始 root 密码的私有配置和服务单元。
执行 `sudo systemctl start wodenbase` 手动启动；如需开机启动，执行
`sudo systemctl enable wodenbase`。源码构建、早期发布包、已有数据、安装路径和服务管理，
详见 [systemd 安装指南](docs/systemd.md)。

使用 `sudo bash ./install-systemd.sh --uninstall` 卸载，配置、数据和服务账户会保留，便于后续重新安装。

### Docker

启动 Docker 后，从 [Docker Hub](https://hub.docker.com/r/ninedata/wodenbase) 拉取已发布镜像并启动数据库。
以下命令选择 `linux/amd64`，ARM 主机需要 x86-64 模拟支持。
请将 `change-me` 替换为自己的密码，并确保 `8738` 端口可用。

```bash
docker pull --platform linux/amd64 ninedata/wodenbase:latest
docker volume create wodenbase-data

docker run -d --platform linux/amd64 --name wodenbase \
  -p 127.0.0.1:8738:8738 \
  -v wodenbase-data:/var/lib/wodenbase \
  -e WB_ROOT_PASSWORD='change-me' \
  ninedata/wodenbase:latest

docker exec -it wodenbase mysql -h127.0.0.1 -P8738 -uroot -p --ssl test
```

使用新数据卷时，输入通过 `WB_ROOT_PASSWORD` 设置的密码。通过 `docker stop wodenbase` 停止，
通过 `docker start wodenbase` 重启；命名卷会保留数据。
通过映射端口建立的桥接/NAT 连接不匹配 `root@localhost`，需要在上述 SQL 会话中创建专用账户供宿主机连接。
镜像包含 TLS、`fast-alloc` 和 MySQL 复制接收端。配置并启动复制通道后即可接收变更。
证书、挂载配置及宿主机连接方法见 [Docker 部署指南](docs/docker.md)；
镜像标签与平台选择见 [Docker Hub 快速开始](docs/dockerhub.md#choose-an-image-version)。

### 平台与发行范围

预编译安装包覆盖 macOS Apple Silicon、Linux x86_64、Linux ARM64 和 Windows x64，Intel Mac 也支持原生源码构建。
Windows 11 和 Windows Server 2022 已完成本地 NTFS 上的前台运行验证。
运行库、CPU 要求与平台验证详情见[硬件与操作系统要求](docs/hardware-and-os-requirements.md)。

## 架构

![wodenbase 架构：MySQL、REST SQL 与 MCP 接入；SQL/GQL、HTAP、AI、向量与图检索；原生存储、事务、内存管理、备份及复制](assets/wodenbase-architecture-zh.svg)

## REST SQL 与 MCP

可选的 [REST SQL API](docs/rest-api.md) 提供参数化 SQL 和 NDJSON 流式输出。
[MCP Server](docs/mcp.md) 提供数据库与表发现、表结构与计划检查、SQL 执行和会话管理工具。

两个接口共用 HTTP 监听端口及 MySQL 账户和权限，支持批处理、通过持久会话使用事务、超时和取消。
API 密钥继承所属账户的当前权限和配额，通过经过 TLS 认证的 MySQL 连接管理。
两个接口均需显式启用，默认使用 HTTPS。

## 为 AI 智能体而构建

智能体的数据需求会随任务变化：添加列、构建索引、写入嵌入向量、存储实体关系，再将检索结果与业务数据连接。
wodenbase 将事务数据、原生向量与属性图存储和检索、通过 SQL 访问外部模型的能力结合起来，
支持检索增强生成（RAG）、GraphRAG、知识库和持久化智能体记忆。

### 在 SQL 中调用模型：生成文本和嵌入向量

- **文本生成**：`AI_GENERATE` 接受提示词或文本消息历史，可对选定数据进行摘要、分类、提取和答案生成。
- **原生嵌入向量**：`AI_EMBED` 返回经过维度校验的 FLOAT32 `VECTOR`，支持文本及通过多模态适配器显式传入的图片 URL/BLOB。`AI_EMBED_DETAIL` 还支持批量文本或图片 URL。
- **本地和远程服务**：通过 SQL 连接对象和模型对象配置 Ollama、OpenAI Responses、兼容 Chat Completions 的服务以及兼容 Embeddings 的服务、DashScope 多模态嵌入和 vLLM Chat Embeddings。模型权重和推理运行在 wodenbase 外部。
- **结构化结果**：配置的部署支持时，可请求符合 JSON Schema 的生成输出；wodenbase 在本地解析并验证结果。`_DETAIL` 函数提供模型修订版本、服务方报告的 token 用量、耗时和明确的调用错误。

AI 函数可用于查询、变量赋值、DML 和显式事务。对于符合条件、仅在最终投影中调用 AI 的自动提交查询，
过滤、连接、排序和 `LIMIT` 会先选定行，再调用模型。过滤或排序中的模型调用可能处理最终结果之外的行。
配置方法和支持的 SQL 上下文见 [LLM 与嵌入调用](docs/ai.md)和 [AI 函数参考](docs/function/ai/README.md)。

### 在线 DDL：随任务演进的表结构

wodenbase 的堆表将行存储与索引分离，因此添加主键无需将堆重组为聚簇表。
模式版本、在线构建和并发变更捕获，可减少受支持的模式变更对业务的中断：

- **在线创建索引和主键**：普通及唯一 B-tree 索引、新增主键都允许在构建期间并发执行 DML。
- **与读取兼容的列变更**：无需重写存储的加列、兼容的类型修改以及部分仅修改元数据的操作，允许普通查询继续运行。
- **在线列类型变更**：支持的物理重写使用影子存储和增量追赶，构建期间允许并发读写。
- **约束与字符集设置**：支持在线外键、CHECK 约束，以及默认字符集/排序规则的元数据变更。

准备和发布阶段仍需同步屏障，部分物理重写和分区操作需要等待读取结束。
支持的算法与锁模式取决于操作、类型和索引。详见
[ALTER TABLE](docs/statement/ddl/alter-table.md)、
[在线列类型变更](docs/online-column-type-change.md)和
[DDL 兼容性边界](docs/mysql80-compatibility.md#table-ddl)。

### 原生属性图：面向 GraphRAG 的数据与检索

wodenbase 原生存储节点、边、标签和属性，通过同一 MySQL 连接使用 GQL 模式匹配、图更新和有界路径遍历。
属性索引、唯一键合并，以及按跳数或权重排序的路径查询，支持知识图谱、实体关联与 GraphRAG。
`GRAPH_TABLE` 将图结果直接用于 SQL 连接与混合检索；向量检索、图扩展与文档查询可以共享同一个 SQL 事务。

在已关闭二进制日志的 `test` 数据库会话中，创建三个关联文档，从 `intro` 出发检索两跳以内的文档：

```sql
USE test;

CREATE GRAPH agent_knowledge ANY PROPERTY GRAPH;
SESSION SET GRAPH agent_knowledge;
CREATE UNIQUE GRAPH INDEX document_key
ON agent_knowledge NODE LABEL Document (key STRING);

INSERT (intro:Document {key: 'intro'}),
       (search:Document {key: 'search'}),
       (rag:Document {key: 'graphrag'}),
       (intro)-[:LINKS_TO]->(search),
       (search)-[:LINKS_TO]->(rag);

MATCH p = TRAIL (:Document {key: 'intro'})-[:LINKS_TO]->{1,2}(related:Document)
RETURN CAST(related.key AS STRING) AS document_key,
       PATH_LENGTH(p) AS hops
ORDER BY hops, document_key;

SESSION RESET GRAPH;
```

查询返回 `search`（1 跳）和 `graphrag`（2 跳）。语法与操作详见
[属性图与 GraphRAG](docs/graph-rag.md)和[图查询指南](docs/graph-queries.md)。
[单语句示例](examples/graph-rag/table-seeds.sql)演示了 SQL 向量检索与图遍历的结合。

### 原生向量：从存储到大规模相似性检索

- **原生 `VECTOR(n, datatype)` 类型**：FLOAT32（默认）、FLOAT16、BFLOAT16、INT8 和 BINARY 保留各自的原生数据表示。数值向量支持 L2、余弦和点积距离；BINARY 支持 Hamming 和 Jaccard。维度上限随数据类型而异，从 FLOAT32 的 16,383 维到 BINARY 的 524,256 位。
- **HNSW 和 IVF 索引**：两者都支持内存存储和分页存储。分页索引页纳入缓冲池和 WAL 管理，允许索引数据量超过内存容量；同时也支持精确 KNN 扫描。
- **显式量化**：`WITH (quantization=sq8|sq4|pq|bq)` 压缩数值索引数据，并使用可见堆值进行最终重排。默认为 `none`；搜索广度和重排预算决定召回率、内存与延迟之间的取舍。
- **统一 SQL**：优化器识别 `ORDER BY distance LIMIT k`，支持参数化查询；向量写入参与事务提交和回滚。

结合 JSONB、全文检索和结构化查询，这些能力可用于语义搜索、知识检索和智能体记忆。
可先阅读[向量数据与相似性搜索指南](docs/vector-search.md)，
再通过[向量类型与索引](docs/vector-indexes.md)了解 HNSW/IVF 存储选项、训练、限制和恢复，以及[向量函数参考](docs/function/vector/README.md)。

### 混合检索：图、全文、向量与标量检索

wodenbase 将 [BM25 与 BM25F 全文检索](docs/fulltext-search.md)、布尔检索、查询扩展，以及词语、`ngram`、混合分词和 `jieba` 中文词典分词，与原生向量检索结合。分词检查、评分解释和高亮帮助应用调优关键词相关性。
SQL `RRF` 表达式通过倒数排名融合，将两到八个独立排序列表合并，可在同一条 SQL 中融合通过 `GRAPH_TABLE` 执行的图检索、全文检索、向量相似性检索和标量排名，支持配置权重和可选的分支得分解释。
详见[图检索分支指南](docs/hybrid-search.md#fuse-a-live-graph-branch)和[完整四路融合 SQL 示例](examples/graph-rag/fused.sql)。
其结果可以继续用于普通连接、CTE、聚合和窗口函数。

应用可以在每个检索分支的候选数量限制之前应用租户、授权、删除状态和模型版本过滤，
再将融合后的 ID 连接回源文本和业务记录。所有分支共享该语句的事务视图。
[混合搜索指南](docs/hybrid-search.md)包含 Python 检索示例、可选的外部重排以及
[LangChain 适配器](examples/python/hybrid_langchain.py)。
检索质量取决于数据、模型和候选窗口。

### 可管控的模型访问与可观测调用

- **模型权限**：`AI_ADMIN` 管理 AI 对象；`AI_USE` 可按模型授权，独立于表读取权限。
- **加密凭据**：API 密钥以加密 Secret 存储。SQL 元数据视图不会暴露解密后的密钥；Secret DDL 要求 TLS。
- **有界执行**：并发、队列、内存、请求速率和输出预算共同约束模型调用。截止时间和 `KILL` 可取消本地等待，可选的节点策略限制出站目标。
- **可观测性**：`SHOW AI MODELS` 和 `information_schema.WB_AI_RUNTIME_STATUS` 提供配置与运行时状态。`EXPLAIN` 显示外部阶段但不调用服务方；`EXPLAIN ANALYZE` 会实际执行。

数据库回滚或取消无法撤销外部服务方已经收到的请求。
详见[管理指南](docs/ai.md#administration-and-visibility)。

### 尝试向量检索和 RETURNING

继续使用 `test` 数据库，在声明为 `NOT NULL` 的 `VECTOR` 列上创建一个小型集合；
`RETURNING` 会直接向调用者返回插入的 ID：

```sql
CREATE TABLE agent_notes (
    id BIGINT PRIMARY KEY,
    content VARCHAR(128),
    embedding VECTOR(3) NOT NULL
);

INSERT INTO agent_notes VALUES
    (1, 'order summary', STRING_TO_VECTOR('[1,0,0]')),
    (2, 'shipping details', STRING_TO_VECTOR('[1,1,0]')),
    (3, 'account settings', STRING_TO_VECTOR('[0,0,2]'))
RETURNING id;

CREATE INDEX idx_agent_notes_embedding ON agent_notes (embedding)
USING HNSW WITH (metric=l2);

SELECT id, content,
       L2_DISTANCE(embedding, STRING_TO_VECTOR('[1,0,0]')) AS distance
FROM agent_notes
ORDER BY distance
LIMIT 2;
```

INSERT 返回 ID `1`、`2`、`3`。查询返回 `order summary` 和 `shipping details`，L2 距离分别为 0 和 1。
HNSW 提供近似最近邻搜索，较大集合上的召回率和性能取决于数据与参数。详见
[CREATE INDEX](docs/statement/ddl/create-index.md)、
[向量函数](docs/function/vector/README.md)和
[INSERT RETURNING](docs/statement/dml/insert.md)。

### 尝试模型调用

按照 [Ollama 配置](docs/ai.md#configure-ollama)完成 `test.local_chat` 和 `test.local_embed` 的配置与授权后，
可通过同一 SQL 连接尝试模型调用：

```sql
SELECT AI_GENERATE('test.local_chat',
                   'Explain how semantic search helps an AI agent.') AS answer;

SET @query_embedding = AI_EMBED('test.local_embed', 'shipping details');
SELECT VECTOR_DIM(@query_embedding) AS embedding_dimensions;
```

使用该查询向量检索由相同模型修订版本、相同向量维度生成的数据集合。
上面 `agent_notes` 中的三维向量仅用于演示，并不属于所配置模型的嵌入空间。

## 高性能 HTAP

HTAP（混合事务与分析处理）让报表直接读取应用正在更新的业务表。
例如，销售看板可以在新订单写入后直接[统计各地区销售排名](#连接并尝试-sql)，无需等待数据导出。

| 设计 | 能力 |
| --- | --- |
| **事务存储** | 堆表、B-tree、MVCC、行锁、WAL、undo 和崩溃恢复，支持 SAVEPOINT 和 XA 两阶段提交。 |
| **基于代价的优化器** | 根据统计信息和代价模型选择访问路径、连接顺序和连接算法，并对符合条件的子查询去相关。 |
| **并行哈希连接** | 在复杂分析 SQL 中利用多核执行连接、扫描和聚合。 |
| **向量化执行与 SIMD** | 批量处理数据，在适用路径上减少逐行分派和计算开销。 |
| **自动减少扫描** | 结合 Zone Maps、分区裁剪、谓词下推、投影裁剪和覆盖索引。 |
| **统一内存管理** | 协调缓冲池、缓存和执行器预算；排序与哈希连接算子支持溢写磁盘。 |

`SHOW WB MEMORY`、`SHOW WB MEMORY SESSIONS` 和 `SHOW ENGINE WB STATUS` 提供内存及引擎诊断信息。
执行路径、并发行为与资源预算，详见[优化器与算子](docs/optimizer-and-operators.md)、
[MVCC 与锁](docs/mvcc-and-locking.md)和[内存配置](docs/configuration-resources.md)。

## MySQL 兼容性

wodenbase 广泛支持 MySQL 核心功能和 SQL 语法，可以通过 MySQL CLI、Connector/J 或其他[经典协议驱动](examples/README.md)接入。
wodenbase 支持预处理语句、二进制结果集、只读服务端游标，以及常用的 DDL、DML、CTE、窗口函数、存储程序和触发器。

迁移应用前，建议重点核对三项。

- **数据迁移**。请将表结构和数据逻辑导入新的 wodenbase 数据目录。wodenbase 使用堆表和独立索引，不能直接打开 InnoDB 数据文件。
- **事务语义**。默认隔离级别为 `READ COMMITTED`。`REPEATABLE READ` 使用快照隔离，不采用 InnoDB 的间隙锁和临键锁。依赖范围加锁的应用需要验证并发插入行为。
- **复制方式**。wodenbase 可作为 MySQL binlog 源或接收端，要求 `ROW` 格式和 `FULL` 行镜像。接收端支持[并行回放](docs/configuration.md#parallel-mysql-replication)独立事务。搭建 wodenbase 物理备库可使用[原生 WAL 复制](docs/native-replication.md)。

SQL 与协议支持范围见 [MySQL 8.0 兼容性矩阵](docs/mysql80-compatibility.md)。数据核验、切换和回退步骤见[迁移指南](docs/mysql-migration.md)。

## MySQL 之外的实用扩展

| 功能 | 用途 |
| --- | --- |
| **FULL OUTER JOIN** | 对比数据集，同时保留两侧未匹配的行。 |
| **CUBE / GROUPING SETS** | 在一条查询中计算多个聚合层级。 |
| **窗口 GROUPS / EXCLUDE** | 表达更多窗口框架和排除规则。 |
| **更宽的 TIMESTAMP 范围** | 支持 2038 年以后的日期，最高到 9999 年。 |
| **序列** | 独立序列对象，提供 `NEXTVAL`、`CURRVAL` 等功能。 |
| **支持 OLD / NEW 的 DML `RETURNING`** | 直接返回修改的行，减少后续查询；多目标操作存在限制。 |
| **`generate_series()`** | 生成整数、小数和日期时间序列，用于时间轴、缺口填充和数据生成。 |
| **TABLESAMPLE** | 通过行/页采样、百分比或精确行数以及可重复采样探索数据。 |
| **B-tree INCLUDE** | 在不加入搜索键的情况下覆盖查询列。 |
| **部分索引** | 只索引满足 WHERE 条件的行，支持条件唯一性及受支持的检索索引。 |
| **`CREATE OR REPLACE` 例程** | 替换存储过程和函数定义，同时保留例程授权。 |
| **SQL ROWID** | 直接定位堆行；物理地址可能被复用。 |

详见 [SQL 能力图谱](docs/mysql80-compatibility.md#select-capabilities)、
[DML RETURNING](docs/dml-returning.md)、[序列](docs/sequences.md)、
[序列生成](docs/generate-series.md)和 [SQL ROWID](docs/rowid.md)。

## 数据保护与原生复制

wodenbase 将恢复能力与直接 SQL 检查结合起来，让运维人员和智能体在恢复整个实例之前，有更多方式调查历史数据。

| 能力 | 带来的价值 |
| --- | --- |
| [回收站](docs/recycle-bin.md) | 在符合条件的 DROP 或 TRUNCATE 操作后，查询和恢复保留的表，包括通过 DROP DATABASE 删除的表。 |
| [时间旅行](docs/mysql80-compatibility.md#time-travel-queries) | 在历史保留窗口内，通过 `FOR SYSTEM_TIME AS OF` 查询和连接历史数据。 |
| [直接查询备份](docs/backup-and-recovery.md) | 以只读方式打开已封存的物理基线，无需复制整个数据库或重放 WAL。 |
| [在线备份与 PITR](docs/backup-and-recovery.md) | 获取完整实例基线、归档后续 WAL、验证恢复输入，并按时间或 LSN 恢复。 |
| [原生 WAL 复制](docs/native-replication.md) | 独立于 MySQL binlog 维护 wodenbase 备库，支持异步或半同步复制以及受控角色切换。 |

回收站默认以保留七天为目标，受过期和磁盘压力回收影响；触发器、外键、行策略和授权不会随表恢复。
WAL 归档需要在全量备份之外单独启用。原生角色切换需要从外部隔离旧主库。

## 性能评测

### 点查询吞吐量

2026 年 11 月 16 日的开发版本在 sysbench 点查测试中，使用 **16 vCPU 实现超过 100 万 QPS**。

| 负载 | wodenbase QPS | P95 延迟 |
| --- | ---: | ---: |
| `oltp_point_select` | **1,327,407.37** | **0.55 ms** |

10 张表共 1 亿行，300 个远程客户端线程，单次运行 300 秒。
完整结果与测试条件见[完整基准报告](docs/sysbench-100m-300clients-2026-11-16.md)。

### 智能索引：无需手动建索引即可减少全表扫描

持久化用户表默认启用自动 **Zone Maps（分段地图）**，利用块级摘要跳过不可能匹配过滤条件的数据，减少为每一种查询模式手动建索引的需要。
摘要缺失或不可信时会回退到普通扫描。

在 **TPC-H SF=10 的 1,500 万行订单数据**上，两库均未创建用户索引，
下表列出 wodenbase 1.0.3 和 MySQL 8.0.46 的查询耗时。

| 查询条件 | wodenbase 耗时中位数（毫秒） | MySQL 耗时中位数（毫秒） | 加速倍数 |
| --- | ---: | ---: | ---: |
| 订单编号（有序字段） | **1.206** | 7,577.824 | **6,281.8 倍** |
| 客户编号（分散字段） | **32.466** | 7,678.232 | **236.5 倍** |

单线程、热缓存，取耗时中位数。完整结果与测试条件见
[无索引查询对比测试](docs/zone-map-no-index-benchmark.md)。

按有序的订单编号查询时，[Zone Maps](docs/zone-maps.md) 将扫描范围从 136,996 个堆页缩小到 64 页。数据布局、过滤条件的选择性和执行引擎的处理速度都会影响加速比。

### MySQL 性能对比

wodenbase **1.1.0** 的结果来自 2026 年 12 月 13 日的测试，MySQL **8.0.46** 的对照数据来自同年 12 月 1 日和 7 日。各项负载分别运行。

| 负载 | wodenbase | MySQL | wodenbase 吞吐量倍数或加速比 |
| --- | --- | --- | --- |
| 点查询 · 1 亿行，20 个客户端 | 407,052 次查询/秒 | 209,711 次查询/秒 | **1.94 倍吞吐量** |
| 只读事务 · 1 亿行，20 个客户端 | 16,839 个事务/秒 | 7,951 个事务/秒 | **2.12 倍吞吐量** |
| 读写事务 · 1 亿行，20 个客户端 | 7,806 个事务/秒 | 4,780 个事务/秒 | **1.63 倍吞吐量** |
| 基于 TPC-C 的 New-Order · 10 个仓库，20 个终端 | 151,238.40 笔提交/分钟 | 117,943.00 笔提交/分钟 | **1.28 倍吞吐量** |
| 基于 TPC-H 的分析 · SF=10，22 条已核验查询的耗时中位数之和 | 51.031 s | 1,216.016 s | **23.83 倍加速** |
| 基于 TPC-DS 的分析 · SF=10，85/99 个查询文件通过结果核验 | 107.243 s | 4,594.374 s | **42.84 倍子集加速** |
| 批量导入 · TPC-H SF=10，`LOAD DATA LOCAL INFILE` | 25.346 s | 370.317 s | **14.61 倍加速** |

TPC 衍生测试未经审计。批量导入计时包含数据加载和持久化提交，二级索引创建与 `ANALYZE` 在计时结束后执行。完整结果、测试方法和条件见[详细对比](docs/performance-comparison.md)。

### 向量检索

2026 年 11 月 24 日的 **Cohere 100 万向量 HNSW** 测试对比了 wodenbase 1.0.3 开发版和 PostgreSQL 18.6 + pgvector 0.8.7。
两边均使用 16 个客户端和相同搜索参数，按余弦距离检索 768 维 FLOAT32 向量的 Top-100。wodenbase 关闭查询候选缓存。

| 数据库内存限制 | wodenbase | PostgreSQL + pgvector | 吞吐量倍数 |
| --- | ---: | ---: | ---: |
| 32 GiB | 5,121 次查询/秒 | 2,142 次查询/秒 | **2.39 倍** |
| 2 GiB | 458 次查询/秒 | 139 次查询/秒 | **3.29 倍** |

同一台 16 vCPU 主机，持久化提交。Recall@100（wodenbase / PostgreSQL）：
32 GiB 为 94.741% / 94.395%，2 GiB 为 95.331% / 94.341%。完整结果与测试条件见
[Cohere 100 万向量基准测试](docs/vector-cohere-1m-hnsw-benchmark-2026-11-24.md)。

## 测试验证

[2026 年 11 月 17 日的 CI 记录](tests/fuzz/README.md#published-ci-snapshot)显示，版本 `1316cbf4` **通过了超过 12,000 项回归测试，执行了超过 100 万次模糊测试输入**。

| 测试领域 | 已验证范围与结果 | 依据 |
| --- | --- | --- |
| 自动化回归 | 三个测试分区共 **12,077 项通过**。 | [CI](https://github.com/yzsind/wodenbase/actions/runs/44028187611) |
| SQL 函数 | **450 个函数名**（含别名）有关联测试；其中 430 个名称有 **1,294 个 fixture 用例**，其余 20 个有专门的集成测试。 | [CI](https://github.com/yzsind/wodenbase/actions/runs/44028187611) |
| 配合 AddressSanitizer 的模糊测试 | **1,065,432 次输入执行；选中的 14/14 个目标全部通过**，共声明 15 个目标。覆盖协议解码、存储、SQL 解析和表达式执行。 | [Safety CI 及产物](https://github.com/yzsind/wodenbase/actions/runs/44028187290) |
| 并发与故障恢复 | **4 项 Jepsen 负载、8 项崩溃/COMMIT 断连恢复用例和 16 种 I/O 故障组合通过**，同时验证了原生复制和半同步复制。 | [Safety CI](https://github.com/yzsind/wodenbase/actions/runs/44028187290) |

故障测试检查已确认的提交能否保留、未完成事务是否不会留下部分写入，以及恢复后数据是否一致。
这些测试使用本地进程，并注入网络或 I/O 故障。测试范围和复现方法见
[Jepsen](tests/jepsen/README.md) 和[模糊测试](tests/fuzz/README.md)指南。

这些数量对应上述运行记录：函数用例已包含在回归套件中，模糊测试按输入执行次数统计。
覆盖范围、未纳入的差分测试目标及其独立运行记录，见[测试范围与历史 CI 记录](tests/fuzz/README.md#published-ci-snapshot)。

## 文档

源码构建与已有数据升级参见[当前源码变更](docs/current-source.md)和[版本迁移指南](docs/changing-versions.md)。
运行下载的发布包时，请使用对应 Git 标签的文档。

| 入口 | 内容 |
| --- | --- |
| [为什么选择 wodenbase](docs/why-wodenbase.md) | HTAP 混合负载、AI 能力、应用收益和性能依据 |
| [文档索引](docs/README.md) | 产品、SQL、运维和实现文档 |
| [功能概览](docs/feature-overview.md) | 能力图谱与实现边界 |
| [AI 模型调用](docs/ai.md) / [混合搜索](docs/hybrid-search.md) | 模型配置、嵌入、生成、权限和检索融合 |
| [SQL 语句](docs/statement/README.md) / [函数](docs/function/README.md) | 语法、语义和使用示例 |
| [部分索引](docs/partial-indexes.md) / [Zone Maps](docs/zone-maps.md) | 带过滤条件的索引与自动扫描剪枝 |
| [时间旅行](docs/time-travel.md) | 历史查询、保留窗口和表结构边界 |
| [配置指南](docs/configuration.md) / [配置模板](wodenbase.cnf.example) | 启动选项、环境变量和运行时设置 |
| [数据目录与恢复](docs/storage-format.md) | 文件作用、格式兼容性、持久性和崩溃恢复 |

`docs/` 下的产品文档使用英文编写。脚本执行、输出格式和 TLS 选项见[客户端手册](docs/wodenbase-cli.md)。

## 问题反馈

请通过 [GitHub Issues](https://github.com/yzsind/wodenbase/issues) 提交缺陷报告。
按照[问题反馈指南](docs/reporting-issues.md)，提供准确的 wodenbase 版本、操作系统、相关日志，以及可复现的步骤和脚本。

wodenbase 采用 [Apache License 2.0](LICENSE) 许可证。

友情链接 [LINUX DO 社区](https://linux.do/)，感谢社区提供交流与反馈的空间。
