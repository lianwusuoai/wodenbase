//! Embedded SQL worker for scripts/chinese_search_bench.py. Keep this source
//! identical in the two checkouts. It uses only public storage and SQL APIs.
use serde::Deserialize;
use serde_json::json;
use std::time::Instant;
use wodenbase::engine::{QueryResponse, StorageQueryEngine};
use wodenbase::storage::naming::index_object_path_by_id;

#[cfg(feature = "fast-alloc")]
#[global_allocator]
static ALLOCATOR: mimalloc::MiMalloc = mimalloc::MiMalloc;

#[derive(Deserialize)]
struct Workload {
    documents: Vec<String>,
    queries: Vec<String>,
    rounds: usize,
}

#[cfg(unix)]
fn peak_rss_bytes() -> Option<u64> {
    let mut usage = std::mem::MaybeUninit::<libc::rusage>::uninit();
    // SAFETY: getrusage writes to a valid rusage and initializes it on success.
    if unsafe { libc::getrusage(libc::RUSAGE_SELF, usage.as_mut_ptr()) } != 0 {
        return None;
    }
    // SAFETY: successful getrusage above initialized usage.
    let rss = unsafe { usage.assume_init() }.ru_maxrss as u64;
    Some(if cfg!(target_os = "macos") {
        rss
    } else {
        rss * 1024
    })
}
#[cfg(not(unix))]
fn peak_rss_bytes() -> Option<u64> {
    None
}

fn literal(text: &str) -> String {
    format!("'{}'", text.replace('\\', "\\\\").replace('\'', "''"))
}

fn ids(e: &StorageQueryEngine, sql: &str) -> Result<Vec<usize>, Box<dyn std::error::Error>> {
    let QueryResponse::ResultSet(set) = e.execute(sql)? else {
        return Err(format!("No rows for {sql}").into());
    };
    set.rows
        .iter()
        .map(|r| Ok(r[0].to_display_string().parse()?))
        .collect()
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mode = std::env::args().nth(1).ok_or("expected parser")?;
    let (parser, options) = match mode.as_str() {
        "jieba" => ("jieba", ""),
        "primary" => ("jieba", " WITH (query_mode='primary')"),
        "mixed1" => ("mixed", " WITH (ngram_size=1)"),
        "mixed2" => ("mixed", " WITH (ngram_size=2)"),
        "ngram1" => ("ngram", " WITH (ngram_size=1)"),
        "ngram2" => ("ngram", " WITH (ngram_size=2)"),
        _ => return Err("unknown parser".into()),
    };
    let Workload {
        documents,
        queries,
        rounds,
    } = serde_json::from_reader(std::io::stdin().lock())?;
    if documents.is_empty() || queries.is_empty() || rounds == 0 {
        return Err("empty workload".into());
    }
    let dir = tempfile::tempdir()?;
    let e = StorageQueryEngine::open(dir.path())?;
    let width = match mode.as_str() {
        "mixed1" | "ngram1" => ",1",
        "mixed2" | "ngram2" => ",2",
        _ => "",
    };
    let preview = format!("SELECT FT_TOKENS('中华人民共和国 北京大学 SKF-6308','{parser}'{width})");
    let before = peak_rss_bytes();
    let start = Instant::now();
    e.execute(&preview)?;
    let cold_ms = start.elapsed().as_secs_f64() * 1000.;
    let loaded = peak_rss_bytes();
    e.execute("CREATE TABLE docs(id INT PRIMARY KEY,body TEXT CHARACTER SET utf8mb4 COLLATE utf8mb4_0900_ai_ci NOT NULL)")?;
    let start = Instant::now();
    for (block, rows) in documents.chunks(500).enumerate() {
        let values = rows
            .iter()
            .enumerate()
            .map(|(i, body)| format!("({},{})", block * 500 + i + 1, literal(body)))
            .collect::<Vec<_>>()
            .join(",");
        e.execute(&format!("INSERT INTO docs VALUES {values}"))?;
    }
    let insert_ms = start.elapsed().as_secs_f64() * 1000.;
    let start = Instant::now();
    e.execute(&format!(
        "CREATE /*+ NO_PARALLEL */ FULLTEXT INDEX ft ON docs(body) WITH PARSER {parser}{options}"
    ))?;
    let build_ms = start.elapsed().as_secs_f64() * 1000.;
    e.db_handle().checkpoint()?;
    let table = e.db_handle().table("test.docs")?;
    let ft = table
        .indexes
        .iter()
        .find(|i| i.is_fulltext())
        .ok_or("missing FTS")?;
    let path = index_object_path_by_id(
        dir.path(),
        table.id,
        table.active_generation,
        ft.index_id,
        "idx",
    );
    let index_bytes = std::fs::metadata(&path)
        .map_err(|err| format!("{}: {err}", path.display()))?
        .len();
    e.execute("ANALYZE TABLE docs")?;
    let mut statements = Vec::new();
    let mut rankings = Vec::new();
    let mut matches = Vec::new();
    for q in &queries {
        let expr = format!("MATCH(body) AGAINST({})", literal(q));
        let sql = format!(
            "SELECT id,{expr} AS score FROM docs WHERE {expr} ORDER BY score DESC,id LIMIT 10"
        );
        let mut all = ids(&e, &format!("SELECT id FROM docs WHERE {expr}"))?;
        all.sort_unstable();
        let top = ids(&e, &sql)?;
        if top.len() != all.len().min(10) || top.iter().any(|id| all.binary_search(id).is_err()) {
            return Err(format!("ranked and full results disagree for {q}").into());
        }
        statements.push(sql);
        rankings.push(top);
        matches.push(all);
    }
    // Warm twice, then rotate the starting query each round. Time only the
    // materialized top-10 SQL request. Compare IDs outside the timed section.
    let mut latencies_us = vec![Vec::<f64>::new(); queries.len()];
    for r in 0..rounds + 2 {
        for i in 0..queries.len() {
            let slot = (i + r) % queries.len();
            let start = Instant::now();
            let response = e.execute(&statements[slot])?;
            let elapsed = start.elapsed().as_secs_f64() * 1e6;
            let QueryResponse::ResultSet(rows) = response else {
                return Err("missing ranking".into());
            };
            if rows.rows.len() != rankings[slot].len()
                || rows
                    .rows
                    .iter()
                    .zip(&rankings[slot])
                    .any(|(row, id)| row[0].to_display_string() != id.to_string())
            {
                return Err(format!("unstable ranking for {}", queries[slot]).into());
            }
            if r >= 2 {
                latencies_us[slot].push(elapsed);
            }
        }
    }
    let changed = documents.len().min(1000);
    let start = Instant::now();
    e.execute(&format!(
        "UPDATE docs SET body=CONCAT('复核 ',body) WHERE id<={changed}"
    ))?;
    let update_ms = start.elapsed().as_secs_f64() * 1000.;
    let start = Instant::now();
    e.execute(&format!("DELETE FROM docs WHERE id<={changed}"))?;
    let delete_ms = start.elapsed().as_secs_f64() * 1000.;
    let peak = peak_rss_bytes();
    e.shutdown()?;
    println!(
        "{}",
        json!({"mode":mode,"rows":documents.len(),"cold_ms":cold_ms,
        "rss_before":before,"rss_loaded":loaded,"rss_peak":peak,
        "insert_ms":insert_ms,"build_ms":build_ms,"index_bytes":index_bytes,
        "changed":changed,"update_ms":update_ms,"delete_ms":delete_ms,
        "top":rankings,"matches":matches,"us":latencies_us})
    );
    Ok(())
}
