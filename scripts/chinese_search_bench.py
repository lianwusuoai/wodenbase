#!/usr/bin/env python3
"""Reproducible embedded FULLTEXT comparison. See docs/chinese-search-benchmark.md."""

import argparse
import hashlib
import json
import math
import os
from pathlib import Path
import platform
import random
from statistics import fmean, median
import subprocess
import sys

# Each tuple is (intent, query, related form, hard negative A, hard negative B).
# Labels belong to the generation templates, never to tokenizer outputs.
TOPICS = [
    ("工业词", "变速箱", "变速 箱", "变速器", "调速箱"),
    ("工业词", "工业机器人", "工业 机器人", "工业自动化", "服务机器人"),
    ("工业词", "伺服电机", "伺服 电机", "伺服控制柜", "步进电机"),
    ("工业词", "滚动轴承", "滚动 轴承", "滚动导轨", "滑动轴承"),
    ("工业词", "不锈钢", "不锈 钢", "不锈合金", "合金钢"),
    ("工业词", "传感器", "传感 器", "传感技术", "感应器"),
    ("地名机构", "北京大学", "北京 大学", "北京理工学院", "大学招生"),
    ("地名机构", "浙江大学", "浙江 大学", "浙江省", "大学排名"),
    ("地名机构", "上海市", "上海 市", "上海路", "海市蜃楼"),
    ("地名机构", "南京市", "南京 市", "南京路", "京市集"),
    ("地名机构", "长江大桥", "长江 大桥", "长江航运", "跨海大桥"),
    ("地名机构", "中华人民共和国", "中华 人民 共和国", "中华文化", "人民广场"),
    ("技术词", "数据库", "数据 库", "数据结构", "仓库"),
    ("技术词", "操作系统", "操作 系统", "操作说明", "监控系统"),
    ("技术词", "人工智能", "人工 智能", "人工审核", "智能终端"),
    ("技术词", "计算机网络", "计算机 网络", "计算机硬件", "网络故障"),
    ("技术词", "自然语言处理", "自然语言 处理", "自然环境", "语言模型"),
    ("技术词", "信息安全", "信息 安全", "信息发布", "安全生产"),
    ("组合词", "驱动轴", "驱动 轴", "驱动器", "主轴"),
    ("组合词", "内六角螺栓", "内六角 螺栓", "内六角扳手", "外六角螺栓"),
    ("组合词", "电机过热", "电机 过热", "电机振动", "电源过热"),
    ("组合词", "数据备份", "数据 备份", "数据校验", "备份策略"),
    ("组合词", "液压油泄漏", "液压油 泄漏", "液压油更换", "管路泄漏"),
    ("组合词", "焊缝检测", "焊缝 检测", "焊缝开裂", "扭矩检测"),
    ("混合编码", "SKF-6308", "SKF 6308", "SKF-6208", "NSK-6308"),
    ("混合编码", "粤B12345", "粤 B12345", "粤C54321", "京B12345"),
    ("混合编码", "M8螺栓", "M8 螺栓", "M6螺栓", "M8垫片"),
    ("混合编码", "PLC控制器", "PLC 控制器", "PLC模块", "温度控制器"),
    ("单字", "泵", "齿轮泵", "叶轮", "液压缸"),
    ("单字", "阀", "安全阀", "密封圈", "调节器"),
    ("单字", "锂", "锂电池", "铅电池", "镍电池"),
    ("单字", "锌", "镀锌", "镀铜", "镀铬"),
]
DOMAIN_TOPICS = [
    ("自定义", "数控机床主轴", "数控机床 主轴", "数控机床", "主轴"),
    ("自定义", "主轴轴承座", "主轴 轴承座", "主轴", "轴承座"),
    ("自定义", "智能装配单元", "智能 装配 单元", "智能终端", "装配单元"),
    ("自定义", "陶瓷主轴模组", "陶瓷 主轴 模组", "陶瓷", "主轴模组"),
    ("自定义", "齿轮箱异响", "齿轮箱 异响", "齿轮箱", "皮带异响"),
    ("自定义", "直线导轨滑块", "直线导轨 滑块", "直线导轨", "滑块"),
    ("自定义", "滚珠丝杠副", "滚珠丝杠 副", "滚珠丝杠", "副轴"),
    ("自定义", "液压缸总成", "液压缸 总成", "液压缸", "制动总成"),
]
DICTIONARY_MODES = ("primary", "industrial", "custom", "tuned")
VARIANTS = ("before", "jieba", "primary", "mixed1", "mixed2", "ngram1", "ngram2")
CONTEXT = ("归档", "复核", "维护", "登记", "审核", "抽检", "验收", "排查")
SUFFIXES = ("技术文档", "巡检清单", "项目记录", "规格说明", "参考资料", "标准规范", "修订历史", "分析报告")


def corpus(rows, seed, topics=TOPICS):
    """Sixteen graded documents per topic, plus independent distractors."""
    rng = random.Random(seed)
    data = []
    for i, (_, term, alternate, _, _) in enumerate(topics):
        for k in range(16):
            # Eight direct mentions, four in running text, four related forms.
            if k < 8:
                body, grade = f"{term} {CONTEXT[k]} {SUFFIXES[(i+k) % 8]}", 3
            elif k < 12:
                body, grade = f"{CONTEXT[k-8]}{term}{SUFFIXES[(i+k) % 8]}", 2
            else:
                body, grade = f"{alternate} {SUFFIXES[(i+k) % 8]}", 1
            data.append((body, i, grade))
    if rows < len(data) + 2 * len(topics):
        raise ValueError(f"need at least {18 * len(topics)} rows to include every negative template")
    while len(data) < rows:
        n = len(data) - 16 * len(topics)
        i = n % len(topics)
        negative = topics[i][3 + (n // len(topics)) % 2]
        data.append((f"{negative} {rng.choice(CONTEXT)} {rng.choice(SUFFIXES)}", i, 0))
    rng.shuffle(data)
    docs = []
    labels = [{} for _ in topics]
    for doc_id, (body, topic, grade) in enumerate(data, 1):
        docs.append(f"{body} R{doc_id:07d}")
        if grade:
            labels[topic][doc_id] = grade
    return docs, labels


def metrics(top, matches, labels):
    if not labels or len(top) != min(10, len(matches)) or len(set(top)) != len(top):
        raise ValueError("invalid ranking")
    candidates = set(matches)
    if len(candidates) != len(matches) or not candidates.issuperset(top):
        raise ValueError("inconsistent candidate IDs")
    def dcg(grades):
        return sum((2**grade - 1) / math.log2(i + 2) for i, grade in enumerate(grades))

    hits = len(set(top).intersection(labels))
    full = len(candidates.intersection(labels))
    return dict(p10=hits/10, r10=hits/len(labels),
                ndcg10=dcg(labels.get(i, 0) for i in top)/dcg(sorted(labels.values(), reverse=True)[:10]),
                precision=full/len(matches) if matches else 0, recall=full/len(labels),
                candidates=len(matches))


def percentiles(values):
    ordered = sorted(values)
    return {f"p{n}_us": ordered[math.ceil(len(ordered)*n/100)-1] for n in (50, 95, 99)}


def summarize(runs, labels, topics=TOPICS):
    first = runs[0]
    for run in runs:
        if run["top"] != first["top"] or run["matches"] != first["matches"]:
            raise ValueError("rankings differ between identical trials")
    queries = []
    for i, (group, term, *_) in enumerate(topics):
        score = metrics(first["top"][i], first["matches"][i], labels[i])
        times = [us for run in runs for us in run["us"][i]]
        queries.append(dict(group=group, query=term, **score, **percentiles(times),
                            top=first["top"][i], us=times))
    def aggregate(items):
        fields = ("p10", "r10", "ndcg10", "precision", "recall", "candidates")
        return {**{name: fmean(q[name] for q in items) for name in fields},
                **percentiles([us for q in items for us in q["us"]])}
    groups = {g: aggregate([q for q in queries if q["group"] == g]) for g in sorted({x[0] for x in topics})}
    trials = [{k: v for k, v in run.items() if k not in ("top", "matches", "us")} for run in runs]
    costs = {k: median(run[k] for run in trials) for k in trials[0]
             if isinstance(trials[0][k], (int, float))}
    result_hash = hashlib.sha256(json.dumps([first["top"], first["matches"]]).encode()).hexdigest()
    return dict(**aggregate(queries), **costs, groups=groups, queries=queries, trials=trials,
                result_sha256=result_hash)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--worker", type=Path, required=True)
    parser.add_argument("--baseline", type=Path, help="compatible older benchmark binary for before or primary_before")
    parser.add_argument("--rows", type=int, default=10000)
    parser.add_argument("--seed", type=int, default=407)
    parser.add_argument("--rounds", type=int, default=20)
    parser.add_argument("--trials", type=int, default=3)
    parser.add_argument("--dictionary-workload", action="store_true",
                        help="include eight additional industrial intents and time online rebuilds")
    parser.add_argument("--modes", choices=VARIANTS + DICTIONARY_MODES[1:] + ("primary_before",), nargs="+")
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    topics = TOPICS + DOMAIN_TOPICS if args.dictionary_workload else TOPICS
    modes = args.modes or (DICTIONARY_MODES if args.dictionary_workload else
                           VARIANTS if args.baseline else VARIANTS[1:])
    if {"before", "primary_before"}.intersection(modes) and args.baseline is None:
        parser.error("before and primary_before require --baseline")
    if min(args.trials, args.rounds) < 1 or len(set(modes)) != len(modes):
        parser.error("positive trials and rounds, unique modes required")
    docs, labels = corpus(args.rows, args.seed, topics)
    payload = json.dumps(dict(documents=docs, queries=[t[1] for t in topics],
                              rounds=args.rounds), ensure_ascii=False).encode()
    env = {k: v for k, v in os.environ.items() if not k.startswith("WB_")}
    env.update(WB_PARALLEL_DEGREE="1", WB_FT_MIN_TOKEN_SIZE="3", WB_FT_MAX_TOKEN_SIZE="84")
    results = {mode: [] for mode in modes}
    hashes = {}
    previous = {"before": "jieba", "primary_before": "primary"}
    for trial in range(args.trials):
        order = list(modes)
        random.Random(args.seed+trial).shuffle(order)
        for mode in order:
            binary = (args.baseline if mode in previous else args.worker).resolve()
            if binary not in hashes:
                with binary.open("rb") as f:
                    hashes[binary] = hashlib.file_digest(f, "sha256").hexdigest()
            print(f"trial {trial+1}/{args.trials}: {mode}", file=sys.stderr, flush=True)
            run = subprocess.run([binary, previous.get(mode, mode)],
                                 input=payload, env=env, stdout=subprocess.PIPE, check=True)
            record = json.loads(run.stdout)
            record["binary_sha256"] = hashes[binary]
            results[mode].append(record)
    report = dict(rows=args.rows, seed=args.seed, rounds=args.rounds, trials=args.trials,
                  host=platform.platform(), workload_sha256=hashlib.sha256(payload).hexdigest(),
                  results={mode: summarize(runs, labels, topics) for mode, runs in results.items()})
    for baseline, current in previous.items():
        if baseline in modes and current in modes:
            if report["results"][baseline]["result_sha256"] != report["results"][current]["result_sha256"]:
                raise ValueError(f"{current} compatibility mode changed candidate IDs or rankings")
    for name, row in report["results"].items():
        extra = ""
        if "rebuild_ms" in row:
            extra = f" rebuild={row['rebuild_ms']:.1f}ms restore={row['rollback_ms']:.1f}ms"
        print(f"{name:14} nDCG@10={row['ndcg10']:.4f} P@10={row['p10']:.4f} "
              f"R@10={row['r10']:.4f} p50={row['p50_us']:.1f}us p95={row['p95_us']:.1f}us "
              f"p99={row['p99_us']:.1f}us build={row['build_ms']:.0f}ms{extra}")
    args.output.parent.mkdir(parents=True, exist_ok=True)
    args.output.write_text(json.dumps(report, ensure_ascii=False, separators=(",", ":"))+"\n", encoding="utf-8")


if __name__ == "__main__":
    main()
