// -init: rebuild corps4/locs4 and corps6/locs6 in ~/.pacmon from
// GeoLite2 CSV zip archives located anywhere under the current directory.
//
// * discovery is recursive and ignores date suffixes (_YYYYMMDD etc.) in
//   both zip file names and zip entry names;
// * zip entries are streamed through an in-memory reader -- nothing is
//   ever extracted to disk;
// * ipv4 and ipv6 block files are written to separate outputs
//   (corps4/locs4 and corps6/locs6 respectively);
// * data inconsistencies are non-fatal: skipped entries and
//   inconsistencies go to stderr, everything else to stdout, and
//   everything to pacmon.log only with -l.  only a
//   missing/unreadable required zip or entry, or an output write
//   failure, is fatal.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::env;
use std::fs::File;
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::net::IpAddr;
use std::path::{Path, PathBuf};

use zip::ZipArchive;

use crate::etc::{init_logging, log};
use crate::ipdata::{pacmon_dir, with_commas};
use crate::subnets::addr_to_int;

#[derive(Default)]
struct FlowStats {
    processed: u64,
    skipped: u64,
    written: u64,
}

#[derive(Default)]
struct Stats {
    counts: BTreeMap<String, u64>,
    // every entry actually skipped (not written), as "[category] detail".
    // printed again as a list in the final summary (see init()).
    skipped: Vec<String>,
    // per-file flow ("<zip> entry <entry> -> <output>") for the summary:
    // data rows processed (header/blank rows excluded), rows skipped
    // while that flow was current, and rows written to the output.
    flows: BTreeMap<String, FlowStats>,
    current_flow: Option<String>,
}

impl Stats {
    // record one inconsistency, printed to stderr/log with no cap.
    fn bad(&mut self, category: &str, detail: String) {
        *self.counts.entry(category.to_string()).or_insert(0) += 1;
        report_skip(format!("inconsistency[{}]: {}", category, detail));
    }

    // record and print one skipped entry: the row/entry is not written.
    // stated immediately, and collected for the final skipped list.
    fn skip(&mut self, category: &str, detail: String) {
        *self.counts.entry(category.to_string()).or_insert(0) += 1;
        self.skipped.push(format!("[{}] {}", category, detail));
        if let Some(flow) = self.current_flow.clone() {
            self.flows.entry(flow).or_default().skipped += 1;
        }
        report_skip(format!("skipped[{}]: {}", category, detail));
    }

    fn begin_flow(&mut self, flow: String) {
        self.flows.entry(flow.clone()).or_default();
        self.current_flow = Some(flow);
    }

    fn end_flow(&mut self) {
        self.current_flow = None;
    }

    fn processed_entry(&mut self) {
        if let Some(flow) = self.current_flow.clone() {
            self.flows.entry(flow).or_default().processed += 1;
        }
    }

    fn written_entry(&mut self) {
        if let Some(flow) = self.current_flow.clone() {
            self.flows.entry(flow).or_default().written += 1;
        }
    }

    fn note(&mut self, category: &str, detail: String) {
        self.bad(category, detail);
    }

    fn inc(&mut self, category: &str) {
        *self.counts.entry(category.to_string()).or_insert(0) += 1;
    }
}

// everything else: stdout, plus log with -l
fn report(msg: String) {
    println!("{}", msg);
    log(msg);
}

// skipped entries + inconsistencies: stderr, plus log with -l
fn report_skip(msg: String) {
    eprintln!("{}", msg);
    log(msg);
}

// final summary: stdout + log, last thing on the terminal
fn report_out(msg: String) {
    report(msg);
}

pub fn init(logging: bool) -> Result<(), String> {
    // pacmon.log only when asked (-l); log() is a no-op otherwise
    if logging {
        init_logging();
    }
    let mut stats = Stats::default();

    let zips = discover_zips();
    let asn_zip = choose_zip("ASN", &zips, &mut stats);
    let city_zip = choose_zip("CITY", &zips, &mut stats);
    let country_zip = choose_zip("COUNTRY", &zips, &mut stats);

    let asn_zip = asn_zip.ok_or_else(|| "no GeoLite2-ASN-CSV_<date>.zip found".to_string())?;
    let city_zip = city_zip.ok_or_else(|| "no GeoLite2-CITY-CSV_<date>.zip found".to_string())?;

    let out_dir = pacmon_dir()
        .ok_or_else(|| "$HOME not set; cannot determine ~/.pacmon".to_string())?;
    std::fs::create_dir_all(&out_dir)
        .map_err(|e| format!("cannot create {}: {}", out_dir.display(), e))?;
    report(format!(
        "writing corps4/locs4 and corps6/locs6 to ~/.pacmon ({})",
        out_dir.display()
    ));

    let corps4_tmp = tmp_path(&out_dir, "corps4");
    let corps6_tmp = tmp_path(&out_dir, "corps6");
    let locs4_tmp = tmp_path(&out_dir, "locs4");
    let locs6_tmp = tmp_path(&out_dir, "locs6");
    let result = (|| -> Result<(), String> {
        build_locs(&city_zip, country_zip.as_deref(), &locs4_tmp, &locs6_tmp, &mut stats)?;
        build_corps(&asn_zip, &corps4_tmp, &corps6_tmp, &mut stats)?;
        Ok(())
    })();
    if let Err(e) = result {
        let _ = std::fs::remove_file(&corps4_tmp);
        let _ = std::fs::remove_file(&corps6_tmp);
        let _ = std::fs::remove_file(&locs4_tmp);
        let _ = std::fs::remove_file(&locs6_tmp);
        return Err(e);
    }

    install(&corps4_tmp, &out_dir.join("corps4"))?;
    install(&corps6_tmp, &out_dir.join("corps6"))?;
    install(&locs4_tmp, &out_dir.join("locs4"))?;
    install(&locs6_tmp, &out_dir.join("locs6"))?;

    report("summary of inconsistencies (category = count):".to_string());
    if stats.counts.is_empty() {
        report("none".to_string());
    }
    for (cat, n) in &stats.counts {
        report(format!("  {} = {}", cat, with_commas(*n as u128)));
    }
    if stats.skipped.is_empty() {
        report_skip("skipped entries: none".to_string());
    } else {
        report_skip(format!("skipped entries ({}):", with_commas(stats.skipped.len() as u128)));
        for s in &stats.skipped {
            report_skip(format!("skipped {}", s));
        }
    }
    report("done".to_string());

    // detailed per-file counts: log only
    let (mut corps4_written, mut corps4_skipped) = (0u64, 0u64);
    let (mut corps6_written, mut corps6_skipped) = (0u64, 0u64);
    let (mut loc4_written, mut loc4_skipped) = (0u64, 0u64);
    let (mut loc6_written, mut loc6_skipped) = (0u64, 0u64);
    for (flow, f) in &stats.flows {
        log(format!("  {}: processed={} written={} skipped={}", flow, with_commas(f.processed as u128), with_commas(f.written as u128), with_commas(f.skipped as u128)));
        if flow.ends_with("-> corps4") {
            corps4_written += f.written;
            corps4_skipped += f.skipped;
        } else if flow.ends_with("-> corps6") {
            corps6_written += f.written;
            corps6_skipped += f.skipped;
        } else if flow.ends_with("-> locs4") {
            loc4_written += f.written;
            loc4_skipped += f.skipped;
        } else if flow.ends_with("-> locs6") {
            loc6_written += f.written;
            loc6_skipped += f.skipped;
        }
    }
    report_out(format!("wrote {} entries to corps4 (skipped {})", with_commas(corps4_written as u128), with_commas(corps4_skipped as u128)));
    report_out(format!("wrote {} entries to corps6 (skipped {})", with_commas(corps6_written as u128), with_commas(corps6_skipped as u128)));
    report_out(format!("wrote {} entries to locs4 (skipped {})", with_commas(loc4_written as u128), with_commas(loc4_skipped as u128)));
    report_out(format!("wrote {} entries to locs6 (skipped {})", with_commas(loc6_written as u128), with_commas(loc6_skipped as u128)));
    Ok(())
}

// path relative to cwd for display; falls back to as-is
fn rel_path(path: &Path) -> String {
    let abs = std::fs::canonicalize(path).unwrap_or_else(|_| {
        if path.is_absolute() {
            path.to_path_buf()
        } else {
            env::current_dir().unwrap_or_default().join(path)
        }
    });
    let cwd = env::current_dir().unwrap_or_default();
    let cwd = std::fs::canonicalize(&cwd).unwrap_or(cwd);

    let a: Vec<_> = abs.components().collect();
    let b: Vec<_> = cwd.components().collect();
    let mut i = 0;
    while i < a.len() && i < b.len() && a[i] == b[i] {
        i += 1;
    }
    let mut parts: Vec<String> = (0..b.len() - i).map(|_| "..".to_string()).collect();
    parts.extend(a[i..].iter().map(|c| c.as_os_str().to_string_lossy().into_owned()));
    if parts.is_empty() {
        ".".to_string()
    } else {
        parts.join("/")
    }
}

fn tmp_path(dir: &Path, name: &str) -> PathBuf {
    dir.join(format!(".{}.{}.tmp", name, std::process::id()))
}

fn install(tmp: &Path, dest: &Path) -> Result<(), String> {
    std::fs::rename(tmp, dest)
        .map_err(|e| format!("failed to install {} -> {}: {}", rel_path(tmp), rel_path(dest), e))
}

// ---------------------------------------------------------------- discovery

#[derive(Clone, Debug)]
struct DiscoveredZip {
    path: PathBuf,
    product: String, // "ASN" | "CITY" | "COUNTRY"
    date: u64,       // YYYYMMDD-ish, 0 if none
}

fn discover_zips() -> Vec<DiscoveredZip> {
    // search cwd recursively
    let mut files: BTreeSet<PathBuf> = BTreeSet::new();
    if let Ok(cwd) = env::current_dir() {
        walk(&cwd, &mut files);
    }

    let mut found = Vec::new();
    for path in files {
        if let Some((product, date)) = classify_zip(&path) {
            found.push(DiscoveredZip { path, product, date });
        }
    }
    found.sort_by(|a, b| a.path.cmp(&b.path));
    found
}

fn walk(dir: &Path, out: &mut BTreeSet<PathBuf>) {
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(_) => return,
    };
    let mut children: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    children.sort();
    for child in children {
        let name = child.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        if child.is_dir() {
            if name == ".git" || name == "target" {
                continue;
            }
            walk(&child, out);
        } else if child.extension().map(|e| e.to_string_lossy().eq_ignore_ascii_case("zip")).unwrap_or(false) {
            let c = std::fs::canonicalize(&child).unwrap_or(child);
            out.insert(c);
        }
    }
}

// strip a trailing date suffix (_20260606, -20260606, _2026-06-06) from a
// file stem; returns (stem-without-date, YYYYMMDD as u64 or 0).
fn strip_date_suffix(stem: &str) -> (String, u64) {
    let bytes = stem.as_bytes();
    // _YYYY-MM-DD
    if bytes.len() >= 11 {
        let sep = bytes[bytes.len() - 11];
        let tail = &stem[stem.len() - 10..];
        let digits: String = tail.chars().filter(|c| *c != '-').collect();
        if (sep == b'_' || sep == b'-')
            && tail.as_bytes()[4] == b'-'
            && tail.as_bytes()[7] == b'-'
            && digits.len() == 8
            && digits.bytes().all(|b| b.is_ascii_digit())
        {
            if let Ok(d) = digits.parse::<u64>() {
                return (stem[..stem.len() - 11].to_string(), d);
            }
        }
    }
    // _YYYYMMDD / -YYYYMMDD
    if bytes.len() >= 9 {
        let sep = bytes[bytes.len() - 9];
        let tail = &stem[stem.len() - 8..];
        if (sep == b'_' || sep == b'-') && tail.bytes().all(|b| b.is_ascii_digit()) {
            if let Ok(d) = tail.parse::<u64>() {
                return (stem[..stem.len() - 9].to_string(), d);
            }
        }
    }
    (stem.to_string(), 0)
}

fn classify_zip(path: &Path) -> Option<(String, u64)> {
    let stem = path.file_stem()?.to_str()?;
    let (base, date) = strip_date_suffix(stem);
    let upper = base.to_uppercase();
    for (needle, product) in [
        ("GEOLITE2-ASN-CSV", "ASN"),
        ("GEOLITE2-CITY-CSV", "CITY"),
        ("GEOLITE2-COUNTRY-CSV", "COUNTRY"),
    ] {
        if upper == needle {
            return Some((product.to_string(), date));
        }
    }
    None
}

fn choose_zip(product: &str, zips: &[DiscoveredZip], stats: &mut Stats) -> Option<PathBuf> {
    let mut cands: Vec<&DiscoveredZip> = zips.iter().filter(|z| z.product == product).collect();
    if cands.is_empty() {
        return None;
    }
    cands.sort_by(|a, b| b.date.cmp(&a.date).then(a.path.cmp(&b.path)));
    let best = cands[0];
    report(format!(
        "{} zip (date {}): {}",
        product,
        if best.date == 0 { "none".to_string() } else { best.date.to_string() },
        rel_path(&best.path)
    ));
    for other in &cands[1..] {
        stats.skip(
            "ignored-older-or-duplicate-zip",
            format!("{} (date {}) not used; using {}", rel_path(&other.path), other.date, rel_path(&best.path)),
        );
    }
    Some(best.path.clone())
}

// ---------------------------------------------------------------- zip entries

fn open_zip(path: &Path) -> Result<ZipArchive<File>, String> {
    let f = File::open(path).map_err(|e| format!("cannot open {}: {}", rel_path(path), e))?;
    ZipArchive::new(f).map_err(|e| format!("cannot read zip {}: {}", rel_path(path), e))
}

fn entry_names(archive: &mut ZipArchive<File>) -> Vec<String> {
    let mut names = Vec::new();
    for i in 0..archive.len() {
        if let Ok(e) = archive.by_index(i) {
            names.push(e.name().to_string());
        }
    }
    names
}

// logical key of a zip entry: basename, .csv stripped, date suffix
// stripped, lowercased.  e.g. "geolite2-city-blocks-ipv4".
fn entry_key(name: &str) -> String {
    let base = name.rsplit('/').next().unwrap_or(name);
    let stem = base.strip_suffix(".csv").unwrap_or(base);
    let (stem, _) = strip_date_suffix(stem);
    stem.to_lowercase()
}

fn find_entry(names: &[String], want_key: &str, zip_path: &Path, stats: &mut Stats) -> Option<String> {
    let mut hits: Vec<&String> = names.iter().filter(|n| entry_key(n) == want_key).collect();
    hits.sort();
    match hits.len() {
        0 => None,
        1 => Some(hits[0].clone()),
        _ => {
            stats.note(
                "duplicate-entry-in-zip",
                format!("{}: {} entries match {}; using {}", rel_path(zip_path), hits.len(), want_key, hits[0]),
            );
            for other in &hits[1..] {
                stats.skip(
                    "duplicate-entry-in-zip",
                    format!("entry {} in {} not used; using {}", other, rel_path(zip_path), hits[0]),
                );
            }
            Some(hits[0].clone())
        }
    }
}

fn report_ignored(names: &[String], used: &HashSet<String>, zip_path: &Path, stats: &mut Stats) {
    stats.begin_flow(format!("{} (ignored entries) -> (unused)", rel_path(zip_path)));
    for n in names {
        if !used.contains(n) {
            stats.skip("ignored-zip-entry", format!("entry {} in {}", n, rel_path(zip_path)));
        }
    }
    stats.end_flow();
}

// ---------------------------------------------------------------- csv parsing

// is the (possibly multi-line) record currently inside a quoted field?
fn record_in_quotes(s: &str) -> bool {
    let mut inq = false;
    let mut chars = s.chars().peekable();
    let mut prev = ',';
    while let Some(c) = chars.next() {
        if inq {
            if c == '"' {
                if chars.peek() == Some(&'"') {
                    chars.next();
                } else {
                    inq = false;
                }
            }
        } else if c == '"' && (prev == ',' || prev == '\n') {
            inq = true;
        }
        prev = c;
    }
    inq
}

fn read_record(reader: &mut impl BufRead) -> Result<Option<String>, String> {
    let mut buf = String::new();
    match reader.read_line(&mut buf) {
        Ok(0) => return Ok(None),
        Ok(_) => {}
        Err(e) => return Err(format!("read error: {}", e)),
    }
    while record_in_quotes(&buf) {
        let mut extra = String::new();
        match reader.read_line(&mut extra) {
            Ok(0) => break,
            Ok(_) => buf.push_str(&extra),
            Err(e) => return Err(format!("read error: {}", e)),
        }
    }
    Ok(Some(buf.trim_end_matches(['\n', '\r']).to_string()))
}

pub fn parse_csv_record(line: &str) -> Vec<String> {
    let mut fields = Vec::new();
    let mut field = String::new();
    let mut inq = false;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        if inq {
            if c == '"' {
                if chars.peek() == Some(&'"') {
                    field.push('"');
                    chars.next();
                } else {
                    inq = false;
                }
            } else {
                field.push(c);
            }
        } else if c == '"' && field.is_empty() {
            inq = true;
        } else if c == ',' {
            fields.push(std::mem::take(&mut field));
        } else {
            field.push(c);
        }
    }
    fields.push(field);
    fields
}

fn csv_escape(field: &str) -> String {
    if field.contains(',') || field.contains('"') || field.contains('\n') || field.contains('\r') {
        format!("\"{}\"", field.replace('"', "\"\""))
    } else {
        field.to_string()
    }
}

fn col(header: &[String], name: &str) -> Option<usize> {
    header.iter().position(|h| h == name)
}

// ---------------------------------------------------------------- cidr

fn mask_for(prefix: u32, width: u32) -> u128 {
    if prefix == 0 {
        return 0;
    }
    if width == 128 && prefix == 128 {
        return u128::MAX;
    }
    ((1u128 << prefix) - 1) << (width - prefix)
}

// returns (masked_addr_int, prefix_len, is_ipv6, host_bits_were_set).
fn parse_cidr(s: &str) -> Option<(u128, u32, bool, bool)> {
    let (addr_s, prefix_s) = s.split_once('/')?;
    let addr: IpAddr = addr_s.trim().parse().ok()?;
    let prefix: u32 = prefix_s.trim().parse().ok()?;
    let (width, is6) = match addr {
        IpAddr::V4(_) => (32, false),
        IpAddr::V6(_) => (128, true),
    };
    if prefix > width {
        return None;
    }
    let raw = addr_to_int(&addr);
    let masked = raw & mask_for(prefix, width);
    Some((masked, prefix, is6, masked != raw))
}

// ---------------------------------------------------------------- corps

fn build_corps(zip_path: &Path, out4_tmp: &Path, out6_tmp: &Path, stats: &mut Stats) -> Result<(), String> {
    let mut archive = open_zip(zip_path)?;
    let names = entry_names(&mut archive);
    let mut used: HashSet<String> = HashSet::new();

    let out4 = File::create(out4_tmp).map_err(|e| format!("cannot create {}: {}", rel_path(out4_tmp), e))?;
    let mut w4 = BufWriter::with_capacity(1 << 20, out4);
    writeln!(w4, "addr,prefix_len,name").map_err(|e| format!("write {}: {}", rel_path(out4_tmp), e))?;
    let out6 = File::create(out6_tmp).map_err(|e| format!("cannot create {}: {}", rel_path(out6_tmp), e))?;
    let mut w6 = BufWriter::with_capacity(1 << 20, out6);
    writeln!(w6, "addr,prefix_len,name").map_err(|e| format!("write {}: {}", rel_path(out6_tmp), e))?;

    let mut seen4: HashSet<u32> = HashSet::new();
    let mut seen6: HashSet<u128> = HashSet::new();
    let (mut written4, mut written6) = (0u64, 0u64);

    for (want, fam, outname) in [("geolite2-asn-blocks-ipv4", "IPv4", "corps4"), ("geolite2-asn-blocks-ipv6", "IPv6", "corps6")] {
        let entry = find_entry(&names, want, zip_path, stats).ok_or_else(|| {
            format!("required entry {} not found in {}; cannot build {}", want, rel_path(zip_path), outname)
        })?;
        used.insert(entry.clone());
        report(format!("{} <- {} entry {}", outname, rel_path(zip_path), entry));
        stats.begin_flow(format!("{} entry {} -> {}", rel_path(zip_path), entry, outname));

        let zipfile = archive.by_name(&entry).map_err(|e| format!("cannot open entry {} in {}: {}", entry, rel_path(zip_path), e))?;
        let mut reader = BufReader::with_capacity(1 << 20, zipfile);
        let header = read_record(&mut reader)?.ok_or_else(|| format!("entry {} in {} is empty", entry, rel_path(zip_path)))?;
        let header = parse_csv_record(&header);
        let i_net = col(&header, "network").ok_or_else(|| format!("{} in {}: no 'network' column", entry, rel_path(zip_path)))?;
        let i_org = col(&header, "autonomous_system_organization")
            .ok_or_else(|| format!("{} in {}: no 'autonomous_system_organization' column", entry, rel_path(zip_path)))?;
        let need = i_net.max(i_org);

        let mut lineno = 1u64;
        while let Some(line) = read_record(&mut reader)? {
            lineno += 1;
            if line.is_empty() {
                continue;
            }
            stats.processed_entry();
            let f = parse_csv_record(&line);
            if f.len() <= need {
                stats.skip("corps-malformed-row", format!("{} {}:{} field-count={} line={:?}", rel_path(zip_path), entry, lineno, f.len(), line));
                continue;
            }
            let org = f[i_org].trim();
            if org.is_empty() {
                stats.skip("corps-empty-organization", format!("{} network={} ({}:{})", fam, f[i_net], entry, lineno));
                continue;
            }
            let (addr_int, prefix, is6, host_bits) = match parse_cidr(&f[i_net]) {
                Some(v) => v,
                None => {
                    stats.skip("corps-bad-cidr", format!("{} network={:?} ({}:{})", fam, f[i_net], entry, lineno));
                    continue;
                }
            };
            if is6 != (fam == "IPv6") {
                stats.skip("corps-wrong-family", format!("{} network={} is not {} ({}:{})", fam, f[i_net], fam, entry, lineno));
                continue;
            }
            if host_bits {
                stats.bad("corps-host-bits-set", format!("{} network={} masked to {}/{} ({}:{})", fam, f[i_net], addr_int, prefix, entry, lineno));
            }
            let duplicate = if is6 { !seen6.insert(addr_int) } else { !seen4.insert(addr_int as u32) };
            if duplicate {
                stats.skip("corps-duplicate-network", format!("{} network={} duplicate of earlier row, first wins ({}:{})", fam, f[i_net], entry, lineno));
                continue;
            }
            if is6 {
                writeln!(w6, "{},{},{}", addr_int, prefix, csv_escape(org))
                    .map_err(|e| format!("write {}: {}", rel_path(out6_tmp), e))?;
                written6 += 1;
            } else {
                writeln!(w4, "{},{},{}", addr_int, prefix, csv_escape(org))
                    .map_err(|e| format!("write {}: {}", rel_path(out4_tmp), e))?;
                written4 += 1;
            }
            stats.written_entry();
            stats.inc(if is6 { "corps-written-ipv6" } else { "corps-written-ipv4" });
        }
        stats.end_flow();
    }
    w4.flush().map_err(|e| format!("write {}: {}", rel_path(out4_tmp), e))?;
    w6.flush().map_err(|e| format!("write {}: {}", rel_path(out6_tmp), e))?;
    report_ignored(&names, &used, zip_path, stats);
    report(format!("corps4 rows written: {}", with_commas(written4 as u128)));
    report(format!("corps6 rows written: {}", with_commas(written6 as u128)));
    stats.inc("corps4-rows-written");
    stats.inc("corps6-rows-written");
    Ok(())
}

// ---------------------------------------------------------------- locs

// geoname_id -> (country_iso_code, city_name)
type PlaceMap = HashMap<String, (String, String)>;

fn load_places(
    archive: &mut ZipArchive<File>,
    zip_path: &Path,
    entry: &str,
    stats: &mut Stats,
) -> Result<MapEntry, String> {
    let zipfile = archive
        .by_name(entry)
        .map_err(|e| format!("cannot open entry {} in {}: {}", entry, rel_path(zip_path), e))?;
    let mut reader = BufReader::with_capacity(1 << 20, zipfile);
    let header = read_record(&mut reader)?
        .ok_or_else(|| format!("entry {} in {} is empty", entry, rel_path(zip_path)))?;
    let header = parse_csv_record(&header);
    let i_id = col(&header, "geoname_id").ok_or_else(|| format!("{} in {}: no 'geoname_id' column", entry, rel_path(zip_path)))?;
    let i_cc = col(&header, "country_iso_code").ok_or_else(|| format!("{} in {}: no 'country_iso_code' column", entry, rel_path(zip_path)))?;
    let i_city = col(&header, "city_name"); // Country-Locations has none
    let need = i_id.max(i_cc).max(i_city.unwrap_or(0));

    let mut map: PlaceMap = HashMap::new();
    let mut lineno = 1u64;
    while let Some(line) = read_record(&mut reader)? {
        lineno += 1;
        if line.is_empty() {
            continue;
        }
        stats.processed_entry();
        let f = parse_csv_record(&line);
        if f.len() <= need {
            stats.skip("locs-entry-malformed-row", format!("{} {}:{} field-count={} line={:?}", rel_path(zip_path), entry, lineno, f.len(), line));
            continue;
        }
        let city = i_city.map(|i| f[i].clone()).unwrap_or_default();
        map.insert(f[i_id].clone(), (f[i_cc].clone(), city));
        stats.written_entry();
    }
    Ok(MapEntry { map, entry: entry.to_string() })
}

struct MapEntry {
    map: PlaceMap,
    entry: String,
}

// cross-check one non-primary locale file against the primary dictionary:
// same geoname_id set and same country_iso_code for every id.  Every
// mismatch is printed individually.
fn verify_locale(
    archive: &mut ZipArchive<File>,
    zip_path: &Path,
    entry: &str,
    primary: &PlaceMap,
    primary_entry: &str,
    stats: &mut Stats,
) -> Result<(), String> {
    let zipfile = archive
        .by_name(entry)
        .map_err(|e| format!("cannot open entry {} in {}: {}", entry, rel_path(zip_path), e))?;
    let mut reader = BufReader::with_capacity(1 << 20, zipfile);
    let header = read_record(&mut reader)?
        .ok_or_else(|| format!("entry {} in {} is empty", entry, rel_path(zip_path)))?;
    let header = parse_csv_record(&header);
    let i_id = col(&header, "geoname_id").ok_or_else(|| format!("{} in {}: no 'geoname_id' column", entry, rel_path(zip_path)))?;
    let i_cc = col(&header, "country_iso_code").ok_or_else(|| format!("{} in {}: no 'country_iso_code' column", entry, rel_path(zip_path)))?;
    let need = i_id.max(i_cc);

    let mut seen: HashSet<String> = HashSet::new();
    let mut lineno = 1u64;
    while let Some(line) = read_record(&mut reader)? {
        lineno += 1;
        if line.is_empty() {
            continue;
        }
        stats.processed_entry();
        let f = parse_csv_record(&line);
        if f.len() <= need {
            stats.skip("locale-malformed-row", format!("{} {}:{} field-count={} line={:?}", rel_path(zip_path), entry, lineno, f.len(), line));
            continue;
        }
        let id = &f[i_id];
        seen.insert(id.clone());
        match primary.get(id) {
            None => stats.bad(
                "locale-id-not-in-primary",
                format!("{} geoname_id={} not in {} ({}:{})", entry, id, primary_entry, entry, lineno),
            ),
            Some((cc, _)) if *cc != f[i_cc] => stats.bad(
                "locale-country-mismatch",
                format!("{} geoname_id={} country={} primary({})={} ({}:{})", entry, id, f[i_cc], primary_entry, cc, entry, lineno),
            ),
            _ => {}
        }
    }
    let mut missing: Vec<&String> = primary.keys().filter(|k| !seen.contains(*k)).collect();
    missing.sort();
    for id in missing {
        stats.bad(
            "locale-missing-id",
            format!("{} geoname_id={} present in {} but missing here", entry, id, primary_entry),
        );
    }
    Ok(())
}

fn load_country_fallback(
    country_zip_path: Option<&Path>,
    stats: &mut Stats,
) -> Result<HashMap<String, String>, String> {
    let mut fallback: HashMap<String, String> = HashMap::new();
    let zip_path = match country_zip_path {
        Some(p) => p,
        None => return Ok(fallback),
    };
    let mut archive = open_zip(zip_path)?;
    let names = entry_names(&mut archive);
    let mut used: HashSet<String> = HashSet::new();

    let mut loc_entries: Vec<String> = names
        .iter()
        .filter(|n| entry_key(n).starts_with("geolite2-country-locations-"))
        .cloned()
        .collect();
    loc_entries.sort();
    let chosen = loc_entries
        .iter()
        .find(|n| entry_key(n) == "geolite2-country-locations-en")
        .or_else(|| loc_entries.first())
        .cloned();
    if let Some(entry) = chosen {
        used.insert(entry.clone());
        stats.begin_flow(format!("{} entry {} -> country fallback dictionary (locs4/locs6)", rel_path(zip_path), entry));
        let loaded_res = load_places(&mut archive, zip_path, &entry, stats);
        stats.end_flow();
        let loaded = loaded_res?;
        for (id, (cc, _city)) in loaded.map {
            fallback.insert(id, cc);
        }
        report(format!(
            "country fallback dictionary from {} entry {} ({} ids)",
            rel_path(zip_path),
            entry,
            with_commas(fallback.len() as u128)
        ));
    } else {
        stats.note(
            "country-zip-no-locs-entry",
            format!("{} contains no Country-Locations entry; no fallback dictionary", rel_path(zip_path)),
        );
    }
    report_ignored(&names, &used, zip_path, stats);
    Ok(fallback)
}

fn build_locs(
    city_zip_path: &Path,
    country_zip_path: Option<&Path>,
    out4_tmp: &Path,
    out6_tmp: &Path,
    stats: &mut Stats,
) -> Result<(), String> {
    let mut archive = open_zip(city_zip_path)?;
    let names = entry_names(&mut archive);
    let mut used: HashSet<String> = HashSet::new();

    // --- places dictionary from City-Locations (prefer -en) ---
    let mut loc_entries: Vec<String> = names
        .iter()
        .filter(|n| entry_key(n).starts_with("geolite2-city-locations-"))
        .cloned()
        .collect();
    loc_entries.sort();
    if loc_entries.is_empty() {
        return Err(format!(
            "no City-Locations entry found in {}; cannot build locs4/locs6",
            rel_path(city_zip_path)
        ));
    }
    let primary_entry = loc_entries
        .iter()
        .find(|n| entry_key(n) == "geolite2-city-locations-en")
        .cloned()
        .unwrap_or_else(|| {
            let e = loc_entries[0].clone();
            stats.note(
                "missing-en-locale",
                format!("no City-Locations-en in {}; using {} (city names will be in that locale; country codes unaffected)", rel_path(city_zip_path), e),
            );
            e
        });
    used.insert(primary_entry.clone());
    stats.begin_flow(format!("{} entry {} -> places dictionary (locs4/locs6)", rel_path(city_zip_path), primary_entry));
    let places_res = load_places(&mut archive, city_zip_path, &primary_entry, stats);
    stats.end_flow();
    let places = places_res?;
    report(format!(
        "places dictionary from {} entry {} ({} ids)",
        rel_path(city_zip_path),
        primary_entry,
        places.map.len()
    ));

    // --- verify other locales against the primary ---
    for entry in loc_entries.iter().filter(|e| **e != primary_entry) {
        used.insert(entry.clone());
        stats.begin_flow(format!("{} entry {} -> verified against {} (no output)", rel_path(city_zip_path), entry, primary_entry));
        let verified = verify_locale(&mut archive, city_zip_path, entry, &places.map, &primary_entry, stats);
        stats.end_flow();
        verified?;
        report(format!("verified locale entry {} against {}", entry, primary_entry));
    }

    // --- optional country fallback dictionary ---
    let country_fallback = load_country_fallback(country_zip_path, stats)?;

    // --- stream City blocks ---
    let out4 = File::create(out4_tmp).map_err(|e| format!("cannot create {}: {}", rel_path(out4_tmp), e))?;
    let mut w4 = BufWriter::with_capacity(1 << 20, out4);
    writeln!(w4, "addr,prefix_len,country,city").map_err(|e| format!("write {}: {}", rel_path(out4_tmp), e))?;
    let out6 = File::create(out6_tmp).map_err(|e| format!("cannot create {}: {}", rel_path(out6_tmp), e))?;
    let mut w6 = BufWriter::with_capacity(1 << 20, out6);
    writeln!(w6, "addr,prefix_len,country,city").map_err(|e| format!("write {}: {}", rel_path(out6_tmp), e))?;

    let mut seen4: HashSet<u32> = HashSet::new();
    let mut seen6: HashSet<u128> = HashSet::new();
    let (mut written4, mut written6) = (0u64, 0u64);

    for (want, fam, outname) in [("geolite2-city-blocks-ipv4", "IPv4", "locs4"), ("geolite2-city-blocks-ipv6", "IPv6", "locs6")] {
        let entry = find_entry(&names, want, city_zip_path, stats).ok_or_else(|| {
            format!("required entry {} not found in {}; cannot build {}", want, rel_path(city_zip_path), outname)
        })?;
        used.insert(entry.clone());
        report(format!("{} <- {} entry {}", outname, rel_path(city_zip_path), entry));
        stats.begin_flow(format!("{} entry {} -> {}", rel_path(city_zip_path), entry, outname));

        let zipfile = archive
            .by_name(&entry)
            .map_err(|e| format!("cannot open entry {} in {}: {}", entry, rel_path(city_zip_path), e))?;
        let mut reader = BufReader::with_capacity(1 << 20, zipfile);
        let header = read_record(&mut reader)?
            .ok_or_else(|| format!("entry {} in {} is empty", entry, rel_path(city_zip_path)))?;
        let header = parse_csv_record(&header);
        let i_net = col(&header, "network").ok_or_else(|| format!("{} in {}: no 'network' column", entry, rel_path(city_zip_path)))?;
        let i_geo = col(&header, "geoname_id").ok_or_else(|| format!("{} in {}: no 'geoname_id' column", entry, rel_path(city_zip_path)))?;
        let i_reg = col(&header, "registered_country_geoname_id");
        let i_rep = col(&header, "represented_country_geoname_id");
        let need = i_net.max(i_geo).max(i_reg.unwrap_or(0)).max(i_rep.unwrap_or(0));

        let mut lineno = 1u64;
        while let Some(line) = read_record(&mut reader)? {
            lineno += 1;
            if line.is_empty() {
                continue;
            }
            stats.processed_entry();
            let f = parse_csv_record(&line);
            if f.len() <= need {
                stats.skip("locs-malformed-row", format!("{} {}:{} field-count={} line={:?}", rel_path(city_zip_path), entry, lineno, f.len(), line));
                continue;
            }
            let (addr_int, prefix, is6, host_bits) = match parse_cidr(&f[i_net]) {
                Some(v) => v,
                None => {
                    stats.skip("locs-bad-cidr", format!("{} network={:?} ({}:{})", fam, f[i_net], entry, lineno));
                    continue;
                }
            };
            if is6 != (fam == "IPv6") {
                stats.skip("locs-wrong-family", format!("{} network={} is not {} ({}:{})", fam, f[i_net], fam, entry, lineno));
                continue;
            }
            if host_bits {
                stats.bad("locs-host-bits-set", format!("{} network={} masked to {}/{} ({}:{})", fam, f[i_net], addr_int, prefix, entry, lineno));
            }
            let duplicate = if is6 { !seen6.insert(addr_int) } else { !seen4.insert(addr_int as u32) };
            if duplicate {
                stats.skip("locs-duplicate-network", format!("{} network={} duplicate of earlier row, first wins ({}:{})", fam, f[i_net], entry, lineno));
                continue;
            }

            let mut geo = f[i_geo].clone();
            if geo.is_empty() {
                let reg = i_reg.map(|i| f[i].clone()).unwrap_or_default();
                stats.bad(
                    "locs-empty-geoname-id-fallback",
                    format!("{} network={} empty geoname_id, using registered_country_geoname_id={} ({}:{})", fam, f[i_net], reg, entry, lineno),
                );
                geo = reg;
            }

            let resolved: Option<(String, String)> = match places.map.get(&geo) {
                Some((cc, city)) => {
                    if cc.is_empty() {
                        stats.skip(
                            "locs-empty-country",
                            format!("{} network={} geoname_id={} has empty country_iso_code in {} ({}:{})", fam, f[i_net], geo, primary_entry, entry, lineno),
                        );
                        continue;
                    }
                    Some((cc.clone(), city.clone()))
                }
                None => match country_fallback.get(&geo) {
                    Some(cc) if !cc.is_empty() => {
                        stats.bad(
                            "locs-geoname-resolved-via-country-fallback",
                            format!("{} network={} geoname_id={} not in {}; resolved via Country-Locations country={} ({}:{})", fam, f[i_net], geo, primary_entry, cc, entry, lineno),
                        );
                        Some((cc.clone(), String::new()))
                    }
                    _ => {
                        stats.skip(
                            "locs-unresolved-geoname-id",
                            format!("{} network={} geoname_id={} not found in {} ({}:{})", fam, f[i_net], geo, primary_entry, entry, lineno),
                        );
                        continue;
                    }
                },
            };
            let (country, city) = resolved.unwrap();

            if let Some(i) = i_rep {
                let rep = &f[i];
                if !rep.is_empty() {
                    if let Some((rep_cc, _)) = places.map.get(rep) {
                        if *rep_cc != country {
                            stats.bad(
                                "locs-represented-country-differs",
                                format!("{} network={} geoname country={} represented_country_geoname_id={} country={}; using geoname country ({}:{})", fam, f[i_net], country, rep, rep_cc, entry, lineno),
                            );
                        }
                    }
                }
            }

            if is6 {
                writeln!(w6, "{},{},{},{}", addr_int, prefix, csv_escape(&country), csv_escape(&city))
                    .map_err(|e| format!("write {}: {}", rel_path(out6_tmp), e))?;
                written6 += 1;
            } else {
                writeln!(w4, "{},{},{},{}", addr_int, prefix, csv_escape(&country), csv_escape(&city))
                    .map_err(|e| format!("write {}: {}", rel_path(out4_tmp), e))?;
                written4 += 1;
            }
            stats.written_entry();
            stats.inc(if is6 { "locs-written-ipv6" } else { "locs-written-ipv4" });
        }
        stats.end_flow();
    }
    w4.flush().map_err(|e| format!("write {}: {}", rel_path(out4_tmp), e))?;
    w6.flush().map_err(|e| format!("write {}: {}", rel_path(out6_tmp), e))?;
    report_ignored(&names, &used, city_zip_path, stats);
    report(format!("locs4 rows written: {}", with_commas(written4 as u128)));
    report(format!("locs6 rows written: {}", with_commas(written6 as u128)));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn test_parse_csv_record() {
        assert_eq!(parse_csv_record("a,b,c"), vec!["a", "b", "c"]);
        assert_eq!(parse_csv_record("\"Cloudflare, Inc.\",13335"), vec!["Cloudflare, Inc.", "13335"]);
        assert_eq!(parse_csv_record("1,24,\"a \"\"quoted\"\" name\""), vec!["1", "24", "a \"quoted\" name"]);
        assert_eq!(parse_csv_record("16777472,24,CN,"), vec!["16777472", "24", "CN", ""]);
    }

    #[test]
    fn test_read_record_embedded_newline() {
        let mut r = BufReader::new(Cursor::new("a,\"line1\nline2\",c\nx,y,z\n"));
        assert_eq!(read_record(&mut r).unwrap().unwrap(), "a,\"line1\nline2\",c");
        assert_eq!(read_record(&mut r).unwrap().unwrap(), "x,y,z");
        assert_eq!(read_record(&mut r).unwrap(), None);
    }

    #[test]
    fn test_strip_date_suffix() {
        assert_eq!(strip_date_suffix("GeoLite2-ASN-CSV_20260606"), ("GeoLite2-ASN-CSV".into(), 20260606));
        assert_eq!(strip_date_suffix("GeoLite2-City-CSV"), ("GeoLite2-City-CSV".into(), 0));
        assert_eq!(strip_date_suffix("x_2026-06-05"), ("x".into(), 20260605));
        assert_eq!(strip_date_suffix("GeoLite2-City-Blocks-IPv4"), ("GeoLite2-City-Blocks-IPv4".into(), 0));
    }

    #[test]
    fn test_entry_key() {
        assert_eq!(entry_key("GeoLite2-City-CSV_20260605/GeoLite2-City-Blocks-IPv4.csv"), "geolite2-city-blocks-ipv4");
        assert_eq!(entry_key("GeoLite2-ASN-Blocks-IPv6.csv"), "geolite2-asn-blocks-ipv6");
    }

    #[test]
    fn test_parse_cidr() {
        assert_eq!(parse_cidr("8.8.8.0/24"), Some((0x08080800, 24, false, false)));
        assert_eq!(parse_cidr("8.8.8.8/24"), Some((0x08080800, 24, false, true)));
        let v6 = parse_cidr("2001:db8::/32").unwrap();
        assert_eq!(v6.1, 32);
        assert!(v6.2);
        assert!(!v6.3);
        assert_eq!(parse_cidr("8.8.8.0/33"), None);
        assert_eq!(parse_cidr("nonsense"), None);
    }

    #[test]
    fn test_flow_stats_counts() {
        let mut stats = Stats::default();
        stats.begin_flow("zip entry X -> out.csv".to_string());
        stats.processed_entry();
        stats.written_entry();
        stats.processed_entry();
        stats.skip("some-category", "detail".to_string());
        stats.end_flow();
        stats.processed_entry(); // no current flow: no-op, must not panic
        let f = &stats.flows["zip entry X -> out.csv"];
        assert_eq!((2, 1, 1), (f.processed, f.written, f.skipped));
        assert_eq!(1, stats.skipped.len());
    }

    #[test]
    fn test_rel_path() {
        // cargo test runs with cwd = package root.
        let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        assert_eq!(rel_path(&manifest), ".");
        assert_eq!(rel_path(&manifest.join("corps")), "corps");
        assert_eq!(rel_path(Path::new("corps")), "corps");
        assert_eq!(rel_path(&manifest.join("src/ipdata/init.rs")), "src/ipdata/init.rs");
    }

    #[test]
    fn test_csv_escape() {
        assert_eq!(csv_escape("plain"), "plain");
        assert_eq!(csv_escape("a,b"), "\"a,b\"");
        assert_eq!(csv_escape("a\"b"), "\"a\"\"b\"");
    }
}
