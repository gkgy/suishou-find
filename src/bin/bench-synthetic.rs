//! Deterministic synthetic benchmark for miao-find's index & search engine.
//! Never touches real user directories or real cached index files.
//!
//! Usage:
//!   bench-synthetic --generate <dir> [--entries 1000000]
//!   bench-synthetic --run <dir> [--rounds 1] [--timings] [--only <phase>]

use miao_find::index::{self, Category, CompactIndex, SearchSession, SortOrder};
use std::{
    fs::{self, File},
    hint::black_box,
    io::{BufWriter, Write},
    path::{Path, PathBuf},
    time::Instant,
};

const MAGIC: &[u8; 8] = b"MIAOIDX3";
const DATE_MAGIC: &[u8; 8] = b"MIAODATE";
const NO_PARENT: u32 = u32::MAX;
const ALIVE: u8 = 1;
const DIRECTORY: u8 = 2;
/// Fixed reference timestamp (2025-10-10T00:00:00Z in ms) so date queries are 100% deterministic.
const ANCHOR_MS: i64 = 1_760_054_400_000;
const DAY_MS: i64 = 86_400_000;

struct Rng(u64);
impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed)
    }
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e3779b97f4a7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d049bb133111eb);
        z ^ (z >> 31)
    }
    fn usize(&mut self, bound: usize) -> usize {
        (self.next_u64() as usize) % bound
    }
}

fn extend_hash(mut hash: u64, bytes: &[u8]) -> u64 {
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

struct Builder {
    roots: Vec<String>,
    parents: Vec<u32>,
    name_starts: Vec<u32>,
    name_lens: Vec<u16>,
    flags: Vec<u8>,
    names: Vec<u8>,
    hashes: Vec<u64>,
    dates: Vec<i64>,
}

impl Builder {
    fn new(roots: Vec<&str>, capacity: usize) -> Self {
        Self {
            roots: roots.into_iter().map(str::to_owned).collect(),
            parents: Vec::with_capacity(capacity),
            name_starts: Vec::with_capacity(capacity),
            name_lens: Vec::with_capacity(capacity),
            flags: Vec::with_capacity(capacity),
            names: Vec::with_capacity(capacity * 18),
            hashes: Vec::with_capacity(capacity),
            dates: Vec::with_capacity(capacity),
        }
    }

    fn push(&mut self, parent: u32, name: &str, is_dir: bool, modified: i64) -> u32 {
        let id = self.parents.len() as u32;
        let start = self.names.len() as u32;
        self.names.extend_from_slice(name.as_bytes());
        self.parents.push(parent);
        self.name_starts.push(start);
        self.name_lens.push(name.len() as u16);
        self.flags.push(ALIVE | if is_dir { DIRECTORY } else { 0 });
        let hash = if parent == NO_PARENT {
            index::hash_path(name)
        } else {
            let p = parent as usize;
            let p_end = self.name_starts[p] as usize + self.name_lens[p] as usize;
            let has_sep = self.parents[p] == NO_PARENT
                && self.name_lens[p] > 0
                && self.names[p_end - 1] == b'/';
            let mut h = self.hashes[p];
            if !has_sep {
                h = extend_hash(h, b"/");
            }
            extend_hash(h, name.as_bytes())
        };
        self.hashes.push(hash);
        self.dates.push(modified);
        id
    }

    fn write_to(&self, dir: &Path) -> Result<(), String> {
        fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        let idx_path = dir.join("index-v3.bin");
        let date_path = dir.join("modified-v1.bin");

        let mut w = BufWriter::with_capacity(
            1024 * 1024,
            File::create(&idx_path).map_err(|e| e.to_string())?,
        );
        w.write_all(MAGIC).map_err(|e| e.to_string())?;
        w.write_all(&(self.roots.len() as u32).to_le_bytes())
            .map_err(|e| e.to_string())?;
        for r in &self.roots {
            w.write_all(&(r.len() as u32).to_le_bytes())
                .map_err(|e| e.to_string())?;
            w.write_all(r.as_bytes()).map_err(|e| e.to_string())?;
        }
        w.write_all(&(self.parents.len() as u64).to_le_bytes())
            .map_err(|e| e.to_string())?;
        w.write_all(&(self.names.len() as u64).to_le_bytes())
            .map_err(|e| e.to_string())?;
        for i in 0..self.parents.len() {
            w.write_all(&self.parents[i].to_le_bytes())
                .map_err(|e| e.to_string())?;
            w.write_all(&self.name_starts[i].to_le_bytes())
                .map_err(|e| e.to_string())?;
            w.write_all(&self.name_lens[i].to_le_bytes())
                .map_err(|e| e.to_string())?;
            w.write_all(&[self.flags[i], 0])
                .map_err(|e| e.to_string())?;
        }
        w.write_all(&self.names).map_err(|e| e.to_string())?;
        w.flush().map_err(|e| e.to_string())?;

        let mut dw = BufWriter::with_capacity(
            1024 * 1024,
            File::create(&date_path).map_err(|e| e.to_string())?,
        );
        dw.write_all(DATE_MAGIC).map_err(|e| e.to_string())?;
        dw.write_all(&(self.parents.len() as u64).to_le_bytes())
            .map_err(|e| e.to_string())?;
        for i in 0..self.parents.len() {
            dw.write_all(&self.hashes[i].to_le_bytes())
                .map_err(|e| e.to_string())?;
            dw.write_all(&self.dates[i].to_le_bytes())
                .map_err(|e| e.to_string())?;
        }
        dw.flush().map_err(|e| e.to_string())?;
        Ok(())
    }
}

fn generate_snapshot(dir: &Path, target_entries: usize) -> Result<(), String> {
    let mut rng = Rng::new(0x51a0_f1ad_2026_0509);
    let roots = vec!["/Applications", "/Library", "/System", "/Users/synth"];
    let mut b = Builder::new(roots, target_entries + 4096);

    let r_apps = b.push(NO_PARENT, "/Applications", true, ANCHOR_MS - 10 * DAY_MS);
    let r_lib = b.push(NO_PARENT, "/Library", true, ANCHOR_MS - 30 * DAY_MS);
    let r_sys = b.push(NO_PARENT, "/System", true, ANCHOR_MS - 100 * DAY_MS);
    let r_home = b.push(NO_PARENT, "/Users/synth", true, ANCHOR_MS - DAY_MS);

    // 1. Applications (~200 apps + nested bundles & helpers)
    let app_names = [
        "Google Chrome.app",
        "WorkBuddy.app",
        "Visual Studio Code.app",
        "Safari.app",
        "MiaoFind.app",
        "Xcode.app",
        "Obsidian.app",
        "Slack.app",
        "Figma.app",
        "WeChat.app",
    ];
    for (i, app) in app_names.iter().enumerate() {
        let app_id = b.push(r_apps, app, true, ANCHOR_MS - (i as i64 + 1) * DAY_MS);
        let contents = b.push(app_id, "Contents", true, ANCHOR_MS - 5 * DAY_MS);
        let macos = b.push(contents, "MacOS", true, ANCHOR_MS - 5 * DAY_MS);
        let res = b.push(contents, "Resources", true, ANCHOR_MS - 5 * DAY_MS);
        let stem = app.strip_suffix(".app").unwrap();
        b.push(macos, stem, false, ANCHOR_MS - 5 * DAY_MS);
        b.push(contents, "Info.plist", false, ANCHOR_MS - 5 * DAY_MS);
        let helper_name = format!("{stem} Helper.app");
        let helper = b.push(contents, &helper_name, true, ANCHOR_MS - 2 * DAY_MS);
        b.push(helper, "Contents", true, ANCHOR_MS - 2 * DAY_MS);
        for j in 0..20 {
            b.push(
                res,
                &format!("icon_{j}.png"),
                false,
                ANCHOR_MS - (j as i64 + 1) * DAY_MS,
            );
        }
    }
    for i in 0..240 {
        let app_id = b.push(
            r_apps,
            &format!("ToolApp{i:03}.app"),
            true,
            ANCHOR_MS - (i as i64 % 60) * DAY_MS,
        );
        let contents = b.push(app_id, "Contents", true, ANCHOR_MS - 20 * DAY_MS);
        b.push(contents, "Info.plist", false, ANCHOR_MS - 20 * DAY_MS);
        b.push(
            contents,
            &format!("ToolApp{i:03} Helper.app"),
            true,
            ANCHOR_MS - 15 * DAY_MS,
        );
    }

    // 2. Personal folders & special subtrees
    let personal_names = [
        "Desktop",
        "Documents",
        "Downloads",
        "Pictures",
        "Movies",
        "Music",
        "AI",
    ];
    let mut personal_dirs = Vec::new();
    for name in personal_names {
        let id = b.push(r_home, name, true, ANCHOR_MS - DAY_MS);
        personal_dirs.push(id);
    }
    let home_projects = b.push(r_home, "Projects", true, ANCHOR_MS - DAY_MS);
    let home_lib = b.push(r_home, "Library", true, ANCHOR_MS - 10 * DAY_MS);
    let home_caches = b.push(home_lib, "Caches", true, ANCHOR_MS - DAY_MS);
    let home_hidden = b.push(r_home, ".cache", true, ANCHOR_MS - DAY_MS);
    let doc_nm = b.push(personal_dirs[1], "node_modules", true, ANCHOR_MS - 5 * DAY_MS);

    // Special named directories matching real queries (/output, /article-share, /ComfyUI, 冷暖站)
    let ai_comfy = b.push(personal_dirs[6], "ComfyUI", true, ANCHOR_MS - DAY_MS);
    let ai_output = b.push(ai_comfy, "output", true, ANCHOR_MS - DAY_MS);
    let pic_output = b.push(personal_dirs[3], "output", true, ANCHOR_MS - DAY_MS);
    let doc_share = b.push(personal_dirs[1], "article-share", true, ANCHOR_MS - DAY_MS);
    let doc_station = b.push(personal_dirs[1], "冷暖站", true, ANCHOR_MS - 2 * DAY_MS);

    let mut special_dirs = vec![ai_comfy, ai_output, pic_output, doc_share, doc_station];
    for i in 0..80 {
        let parent = special_dirs[i % special_dirs.len()];
        let sub = b.push(
            parent,
            &format!("batch_{i:02}"),
            true,
            ANCHOR_MS - (i as i64 % 20) * DAY_MS,
        );
        special_dirs.push(sub);
    }

    // Build a realistic directory forest under each root
    let dir_words = [
        "src",
        "docs",
        "assets",
        "output",
        "models",
        "reports",
        "backup",
        "photos",
        "videos",
        "notes",
        "archive",
        "data",
        "tests",
        "vendor",
        "scripts",
        "cache",
        "框架",
        "冷暖站",
        "项目资料",
        "设计稿",
    ];
    let mut bucket_dirs: Vec<u32> = Vec::with_capacity(8000);
    bucket_dirs.extend_from_slice(&personal_dirs);
    bucket_dirs.extend_from_slice(&special_dirs);
    bucket_dirs.push(home_projects);
    bucket_dirs.push(home_caches);
    bucket_dirs.push(home_hidden);
    bucket_dirs.push(doc_nm);

    let sys_roots = [r_sys, r_lib];
    for &sr in &sys_roots {
        for i in 0..300 {
            let d1 = b.push(
                sr,
                &format!("{}_{i:03}", dir_words[i % dir_words.len()]),
                true,
                ANCHOR_MS - (rng.usize(365) as i64) * DAY_MS,
            );
            bucket_dirs.push(d1);
            for j in 0..6 {
                let d2 = b.push(
                    d1,
                    &format!("sub_{j}_{}", dir_words[(i + j) % dir_words.len()]),
                    true,
                    ANCHOR_MS - (rng.usize(365) as i64) * DAY_MS,
                );
                bucket_dirs.push(d2);
            }
        }
    }
    for &pd in &personal_dirs {
        for i in 0..120 {
            let d1 = b.push(
                pd,
                &format!("{}_{i:03}", dir_words[i % dir_words.len()]),
                true,
                ANCHOR_MS - (rng.usize(180) as i64) * DAY_MS,
            );
            bucket_dirs.push(d1);
            for j in 0..4 {
                let d2 = b.push(
                    d1,
                    &format!("part_{j}_{}", dir_words[(i + j) % dir_words.len()]),
                    true,
                    ANCHOR_MS - (rng.usize(90) as i64) * DAY_MS,
                );
                bucket_dirs.push(d2);
            }
        }
    }
    for i in 0..200 {
        let p = b.push(
            home_projects,
            &format!("repo_{i:03}"),
            true,
            ANCHOR_MS - (rng.usize(120) as i64) * DAY_MS,
        );
        let s = b.push(p, "src", true, ANCHOR_MS - (rng.usize(60) as i64) * DAY_MS);
        b.push(p, "Cargo.toml", false, ANCHOR_MS - (rng.usize(60) as i64) * DAY_MS);
        b.push(p, "README.md", false, ANCHOR_MS - (rng.usize(60) as i64) * DAY_MS);
        bucket_dirs.push(p);
        bucket_dirs.push(s);
    }

    // 3. Populate files up to target_entries
    let stems = [
        "report",
        "notes",
        "output",
        "photo",
        "image",
        "capture",
        "baby_smile",
        "SCADA_log",
        "冷暖站_运行记录",
        "供热调度表",
        "扫码记录",
        "FreeVideo_clip",
        "article_draft",
        "meeting",
        "index",
        "main",
        "handler",
        "config",
        "readme",
        "changelog",
        "dataset",
        "model_weights",
        "invoice",
        "contract",
        "diagram",
        "screen_shot",
        "audio_track",
        "archive_pack",
        "cache_blob",
        "temp_chunk",
    ];
    let exts = [
        "md", "pdf", "png", "jpg", "jpeg", "webp", "gif", "svg", "rs", "py", "ts", "js", "json",
        "toml", "yaml", "txt", "csv", "docx", "xlsx", "mp4", "mov", "mp3", "wav", "zip", "tar",
        "gz", "dylib", "plist", "dat", "bin", "o", "log", "tmp", "bak", "lock",
    ];

    let mut seq = 0usize;
    while b.parents.len() < target_entries {
        let dir_id = if seq % 20 == 0 {
            special_dirs[rng.usize(special_dirs.len())]
        } else {
            bucket_dirs[rng.usize(bucket_dirs.len())]
        };
        let stem = stems[rng.usize(stems.len())];
        let ext = exts[rng.usize(exts.len())];
        // ~12% of files modified within last 7 days, rest spread over 365 days
        let age_ms = if rng.usize(100) < 12 {
            (rng.usize(7 * 86_400) as i64) * 1000
        } else {
            (rng.usize(365 * 86_400) as i64) * 1000
        };
        let modified = ANCHOR_MS - age_ms;
        let name = if seq % 37 == 0 {
            format!("{stem}_{seq:06}.{ext}").to_uppercase()
        } else {
            format!("{stem}_{seq:06}.{ext}")
        };
        b.push(dir_id, &name, false, modified);
        seq += 1;
    }

    b.write_to(dir)?;
    println!("generated_entries={}", b.parents.len());
    Ok(())
}

fn digest_ids(ids: &[usize]) -> u64 {
    let mut h = 0xcbf29ce484222325u64;
    h ^= ids.len() as u64;
    h = h.wrapping_mul(0x100000001b3);
    for &id in ids {
        h ^= id as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

fn personal_roots() -> Vec<PathBuf> {
    [
        "/Applications",
        "/Users/synth/Desktop",
        "/Users/synth/Documents",
        "/Users/synth/Downloads",
        "/Users/synth/Pictures",
        "/Users/synth/Movies",
        "/Users/synth/Music",
        "/Users/synth/AI",
    ]
    .into_iter()
    .map(PathBuf::from)
    .collect()
}

fn run_suite(dir: &Path, rounds: usize, show_timings: bool, only: Option<&str>) -> Result<(), String> {
    let idx_path = dir.join("index-v3.bin");
    let date_path = dir.join("modified-v1.bin");

    let t_load = Instant::now();
    let index: CompactIndex = index::load_compact_with_dates(&idx_path, &date_path)?;
    let load_ms = t_load.elapsed().as_secs_f64() * 1000.0;

    index::warm_up_parallel_search();

    let t_mask = Instant::now();
    let mask = index.personal_mask(&personal_roots());
    let mask_ms = t_mask.elapsed().as_secs_f64() * 1000.0;
    let personal_count = mask.iter().filter(|&&v| v).count();

    let since_7d = ANCHOR_MS - 7 * DAY_MS;
    let until_7d = ANCHOR_MS;

    let mut total_digest = 0xcbf29ce484222325u64;
    let mut mix = |tag: &str, h: u64, count: usize, ms: f64| {
        total_digest ^= h;
        total_digest = total_digest.wrapping_mul(0x100000001b3);
        if show_timings {
            eprintln!("{tag},{count},{ms:.3}");
        }
    };

    if show_timings {
        eprintln!("phase,count,ms");
        eprintln!("load_compact_with_dates,{},{load_ms:.3}", index.len());
        eprintln!("personal_mask,{personal_count},{mask_ms:.3}");
    }

    let run_phase = |name: &str| only.is_none_or(|o| o == name);

    for _round in 0..rounds {
        if run_phase("name") {
            let cases = [
                ("output", SortOrder::Relevance),
                ("pdf", SortOrder::Relevance),
                ("md", SortOrder::Relevance),
                ("md", SortOrder::Name),
                ("md", SortOrder::Latest),
                ("SCADA", SortOrder::Relevance),
                ("冷暖站 md", SortOrder::Relevance),
                ("不存在xyz987", SortOrder::Relevance),
                ("Cargo.toml", SortOrder::Relevance),
                ("photo png", SortOrder::Relevance),
                ("a", SortOrder::Relevance),
            ];
            for (q, order) in cases {
                let t = Instant::now();
                let res = black_box(index::search_sorted_with_scope(
                    &index,
                    q,
                    500,
                    Category::All,
                    order,
                    false,
                ));
                let ms = t.elapsed().as_secs_f64() * 1000.0;
                mix(&format!("name:{q}:{order:?}"), digest_ids(&res), res.len(), ms);
            }
        }

        if run_phase("path") {
            let cases = [
                ("output", SortOrder::Relevance),
                ("pdf", SortOrder::Latest),
                ("md", SortOrder::Relevance),
                ("冷暖站 md", SortOrder::Relevance),
                ("SCADA", SortOrder::Relevance),
            ];
            for (q, order) in cases {
                let t = Instant::now();
                let res = black_box(index::search_sorted_with_scope(
                    &index,
                    q,
                    500,
                    Category::All,
                    order,
                    true,
                ));
                let ms = t.elapsed().as_secs_f64() * 1000.0;
                mix(&format!("path:{q}:{order:?}"), digest_ids(&res), res.len(), ms);
            }
        }

        if run_phase("filter") {
            let cases = [
                ("", Category::Image, SortOrder::Latest, true, Some(since_7d), None, true),
                ("/output", Category::Image, SortOrder::Latest, true, Some(since_7d), None, true),
                ("/output baby", Category::Image, SortOrder::Latest, true, Some(since_7d), None, true),
                ("/article-share", Category::Image, SortOrder::Latest, true, Some(since_7d), None, true),
                ("/output", Category::Image, SortOrder::Latest, true, Some(since_7d), Some(until_7d), true),
                ("", Category::Document, SortOrder::Latest, true, None, None, false),
                ("md", Category::Document, SortOrder::Relevance, true, None, None, false),
                ("", Category::Code, SortOrder::Name, true, None, None, false),
                ("chrome", Category::Application, SortOrder::Relevance, false, None, None, false),
                ("work buddy", Category::Application, SortOrder::Relevance, false, None, None, false),
            ];
            for (q, cat, order, use_personal, since, until, raster) in cases {
                let t = Instant::now();
                let res = black_box(index::search_with_date_range(
                    &index,
                    q,
                    500,
                    cat,
                    order,
                    false,
                    use_personal.then_some(mask.as_slice()),
                    since,
                    until,
                    raster,
                ));
                let ms = t.elapsed().as_secs_f64() * 1000.0;
                mix(
                    &format!("filter:{q}:{cat:?}:{order:?}"),
                    digest_ids(&res),
                    res.len(),
                    ms,
                );
            }
        }

        if run_phase("paging") {
            let cases = [
                ("a", SortOrder::Relevance),
                ("md", SortOrder::Relevance),
                ("md", SortOrder::Name),
                ("md", SortOrder::Latest),
                ("/ComfyUI", SortOrder::Latest),
            ];
            for (q, order) in cases {
                let t = Instant::now();
                let mut s = SearchSession::new(
                    &index,
                    q,
                    Category::All,
                    order,
                    false,
                    None,
                    None,
                    None,
                    false,
                );
                let total = s.total();
                let p0 = black_box(s.page(0, 500));
                let p1 = black_box(s.page(1, 500));
                let mid = (total.div_ceil(500) / 2).max(1);
                let pm = black_box(s.page(mid, 500));
                let ms = t.elapsed().as_secs_f64() * 1000.0;
                let h = digest_ids(&p0) ^ digest_ids(&p1).rotate_left(7) ^ digest_ids(&pm).rotate_left(13);
                mix(&format!("paging:{q}:{order:?}"), h, total, ms);
            }
        }
    }

    // Strict deterministic stdout for equivalence verification (no timing noise!)
    println!(
        "entries={} personal={} rounds={} digest={:016x}",
        index.len(),
        personal_count,
        rounds,
        total_digest
    );
    Ok(())
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let mut mode = None;
    let mut dir = None;
    let mut entries = 1_000_000usize;
    let mut rounds = 1usize;
    let mut timings = false;
    let mut only: Option<String> = None;

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--generate" => {
                mode = Some("generate");
                i += 1;
                dir = Some(args.get(i).expect("missing value for --generate").clone());
            }
            "--run" => {
                mode = Some("run");
                i += 1;
                dir = Some(args.get(i).expect("missing value for --run").clone());
            }
            "--entries" => {
                i += 1;
                entries = args
                    .get(i)
                    .expect("missing value for --entries")
                    .parse()
                    .expect("valid --entries");
            }
            "--rounds" => {
                i += 1;
                rounds = args
                    .get(i)
                    .expect("missing value for --rounds")
                    .parse()
                    .expect("valid --rounds");
            }
            "--timings" => {
                timings = true;
            }
            "--only" => {
                i += 1;
                only = Some(args.get(i).expect("missing value for --only").clone());
            }
            other => panic!("unknown arg: {other}"),
        }
        i += 1;
    }

    let dir = PathBuf::from(dir.expect("missing <dir>"));
    match mode {
        Some("generate") => generate_snapshot(&dir, entries).unwrap(),
        Some("run") => run_suite(&dir, rounds, timings, only.as_deref()).unwrap(),
        _ => panic!("usage: bench-synthetic --generate <dir> | --run <dir> [--rounds N] [--timings]"),
    }
}
