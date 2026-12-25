//! Online dictionary change with an independent autocommit writer and reader.
//! cargo run --release --example jieba_rebuild_bench -- 100000
use serde_json::json;
use std::thread;
use std::time::{Duration, Instant};
use wodenbase::engine::{QueryResponse, SessionContext, StorageQueryEngine};

#[cfg(feature = "fast-alloc")]
#[global_allocator]
static ALLOCATOR: mimalloc::MiMalloc = mimalloc::MiMalloc;

const REBUILD: &str = "ALTER TABLE parts ALTER INDEX ft REBUILD WITH (dictionary='industrial'), ALGORITHM=INPLACE, LOCK=NONE";
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let rows = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "100000".into())
        .parse::<usize>()?;
    if !(1_000..=1_000_000).contains(&rows) {
        return Err("expected 1000 to 1000000 source documents".into());
    }
    let dir = tempfile::tempdir()?;
    let e = StorageQueryEngine::open(dir.path())?;
    e.execute("CREATE TABLE parts(id INT PRIMARY KEY,body TEXT)")?;
    let text = [
        "电机过热 维护",
        "电机 振动",
        "伺服电机驱动轴 巡检",
        "焊缝检测 记录",
    ];
    for start in (0..rows).step_by(500) {
        let batch = (start..rows.min(start + 500))
            .map(|id| format!("({id},'{} R{id:07}')", text[id % text.len()]))
            .collect::<Vec<_>>()
            .join(",");
        e.execute(&format!("INSERT INTO parts VALUES {batch}"))?;
    }
    e.execute(
        "CREATE FULLTEXT INDEX ft ON parts(body) WITH PARSER jieba WITH (query_mode='primary')",
    )?;
    let old = e.db_handle().table("parts")?;
    let mut samples = Vec::new();
    let epoch = Instant::now();
    let elapsed = thread::scope(|scope| -> Result<_, Box<dyn std::error::Error>> {
        let ddl = scope.spawn(|| {
            let mut s = SessionContext::default();
            s.connection_id = 9001;
            let start = Instant::now();
            e.execute_with_session(&mut s, REBUILD)?;
            Ok::<_, wodenbase::engine::QueryError>(start.elapsed().as_secs_f64() * 1000.)
        });
        let mut writer = SessionContext::default();
        writer.connection_id = 9002;
        let mut reader = SessionContext::default();
        reader.connection_id = 9003;
        while !ddl.is_finished() {
            let active = e
                .db_handle()
                .alter_copy_job_snapshots()
                .into_iter()
                .any(|job| {
                    job.table_id == old.id && job.state == "INDEX_BUILD" && job.prepare_us > 0
                });
            if active {
                let id = rows + samples.len();
                let start = Instant::now();
                e.execute_with_session(
                    &mut writer,
                    &format!("INSERT INTO parts VALUES({id},'电机过热 replayprobe')"),
                )?;
                let insert_us = start.elapsed().as_secs_f64() * 1e6;
                let read = Instant::now();
                let sql = format!(
                    "SELECT id FROM parts WHERE id={id} AND MATCH(body) AGAINST('replayprobe')"
                );
                let QueryResponse::ResultSet(rs) =
                    e.execute_with_session(&mut reader, &sql)?.materialize()?
                else {
                    return Err("missing reader result".into());
                };
                if rs.rows.len() != 1 || rs.rows[0][0].to_display_string() != id.to_string() {
                    return Err("reader missed committed insert".into());
                }
                samples.push((
                    start.duration_since(epoch).as_micros() as u64,
                    insert_us,
                    read.elapsed().as_secs_f64() * 1e6,
                ));
            }
            thread::sleep(Duration::from_millis(2));
        }
        Ok(ddl.join().map_err(|_| "DDL worker panicked")??)
    })?;
    let job = e
        .db_handle()
        .alter_copy_job_snapshots()
        .into_iter()
        .filter(|j| j.table_id == old.id)
        .max_by_key(|j| j.job_id)
        .ok_or("no DDL history")?;
    let current = e.db_handle().table("parts")?;
    let index_id = |table: &wodenbase::storage::TableSchema| {
        table
            .indexes
            .iter()
            .find(|i| i.is_fulltext())
            .unwrap()
            .index_id
    };
    if old.id != current.id
        || old.active_generation != current.active_generation
        || index_id(&old) == index_id(&current)
        || job.state != "COMMITTED"
        || samples.is_empty()
    {
        return Err("no concurrent writes or incorrect publication".into());
    }
    let verify = |e: &StorageQueryEngine| -> Result<(), Box<dyn std::error::Error>> {
        for (query, expected) in [
            ("replayprobe", samples.len()),
            ("电机过热", rows.div_ceil(4) + samples.len()),
        ] {
            let sql = format!("SELECT COUNT(*) FROM parts WHERE MATCH(body) AGAINST('{query}')");
            let QueryResponse::ResultSet(rs) = e.execute(&sql)? else {
                return Err("missing count".into());
            };
            if rs.rows[0][0].to_display_string() != expected.to_string() {
                return Err(format!(
                    "mismatch for {query}, expected {expected}, got {:?}",
                    rs.rows
                )
                .into());
            }
        }
        Ok(())
    };
    verify(&e)?;
    e.shutdown()?;
    drop(e);
    let e = StorageQueryEngine::open(dir.path())?;
    verify(&e)?;
    e.shutdown()?;
    let mut latencies: Vec<_> = samples.iter().map(|s| s.1).collect();
    latencies.sort_by(f64::total_cmp);
    let mut reads: Vec<_> = samples.iter().map(|s| s.2).collect();
    reads.sort_by(f64::total_cmp);
    let mut slow = samples.iter().enumerate().collect::<Vec<_>>();
    slow.sort_unstable_by(|(_, a), (_, b)| b.1.total_cmp(&a.1));
    let slowest: Vec<_> = slow
        .iter()
        .take(10)
        .map(|(i, s)| {
            json!({
                "id": rows+i, "start_us":s.0, "insert_us":s.1, "read_us":s.2,
            })
        })
        .collect();
    if let Some(path) = std::env::var_os("WB_REBUILD_SAMPLES") {
        use std::io::Write;
        let mut out = std::io::BufWriter::new(std::fs::File::create_new(path)?);
        writeln!(out, "id,start_us,insert_us,read_us")?;
        for (i, (at, us, read)) in samples.iter().enumerate() {
            writeln!(out, "{},{at},{us:.3},{read:.3}", rows + i)?;
        }
        out.flush()?;
    }
    let above = |ms: f64| latencies.iter().filter(|&&us| us > ms * 1000.).count();
    let pct = |p: usize| latencies[(samples.len() * p).div_ceil(100) - 1];
    println!(
        "{}",
        json!({"rows":rows,"committed_inserts":samples.len(),"rebuild_ms":elapsed,
        "insert_p50_us":pct(50),"insert_p95_us":pct(95),"insert_p99_us":pct(99),
        "insert_max_us":pct(100),"insert_p999_us":latencies[(latencies.len()*999).div_ceil(1000)-1],
        "over_5ms":above(5.),"over_10ms":above(10.),"over_50ms":above(50.),"over_100ms":above(100.),
        "read_max_us":reads[reads.len()-1],"read_p99_us":reads[(reads.len()*99).div_ceil(100)-1],
        "slowest":slowest,"prepare_us":job.prepare_us,"publish_us":job.publish_us,
        "captured_entries":job.captured_entries,"replayed_rows":job.replayed_rows,
        "barrier_wait_us":job.barrier_wait_us,"replay_us":job.replay_us,"reopen_verified":true})
    );
    Ok(())
}
