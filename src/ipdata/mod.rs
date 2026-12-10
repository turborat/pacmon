pub mod init;

// Ipdata tables are corps.csv and locations.csv, (re)generated in the
// project root by `pacmon -init` -- see init.rs.  They are loaded at
// runtime -- see load_corps / load_locations below.
//
// file search order for each CSV:
//   1. ~/<file>   ($HOME)
//   2. $APPDIR/usr/share/pacmon/<file>    (bundled appimage copy)
//   3. <exe_dir>/../share/pacmon/<file>   (extracted appdir)
//   4. ./<file>   (cwd-relative; the project root in dev/test runs)

use std::collections::BTreeMap;
use std::env;
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use crate::etc::log;
use crate::subnets::{addr_to_int};

pub struct IpData {
    corps: BTreeMap<u128, Corp>,
    locations: BTreeMap<u128, Location>,
}

pub struct Corp {
    pub bit_mask: u128,
    pub name: String
}

pub struct Location {
    pub bit_mask: u128,
    pub city: String,
    pub country: String
}

impl IpData {
    pub fn new() -> Self {
        IpData {
            corps: load_corps(),
            locations: load_locations(),
        }
    }

    pub fn company(&self, addr:&IpAddr) -> Option<String> {
        let ip_int = addr_to_int(addr);
        if let Some((&subnet, &ref corp)) = self.corps.range(..=ip_int).next_back() {
            if same_subnet(ip_int, subnet, corp.bit_mask) {
              return Some(corp.name.to_string());
            } 
        }
        None
    }

    pub fn cc(&self, addr:&IpAddr) -> String {
        let ip_int = addr_to_int(addr);
        if let Some((&subnet, &ref location)) = self.locations.range(..=ip_int).next_back() {
            if same_subnet(ip_int, subnet, location.bit_mask) {
              return location.country.to_string();
            }
        }
        return "?".to_string(); 
    }
}


fn report_loaded(path: &Path, rows: usize, elapsed: Duration) {
    let msg = format!("loaded {} ({} rows) in {} ms",
                      path.display(), rows, elapsed.as_millis());
    eprintln!("{}", msg);
    log(msg);
}

fn find_ipdata_file(filename: &str) -> PathBuf {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Ok(home) = env::var("HOME") {
        if !home.is_empty() {
            candidates.push(PathBuf::from(home).join(filename));
        }
    }
    if let Ok(appdir) = env::var("APPDIR") {
        if !appdir.is_empty() {
            candidates.push(PathBuf::from(appdir).join("usr/share/pacmon").join(filename));
        }
    }
    if let Ok(exe) = env::current_exe() {
        if let Some(usr) = exe.parent().and_then(|dir| dir.parent()) {
            candidates.push(usr.join("share/pacmon").join(filename));
        }
    }
    candidates.push(PathBuf::from(filename));

    for candidate in &candidates {
        if candidate.is_file() {
            return candidate.clone();
        }
    }
    panic!("ipdata file {} not found; searched {:?} \
            (copy corps.csv and locations.csv to ~, or run pacmon from a \
             directory containing them, e.g. the project root; regenerate \
             them there with `pacmon -init`)",
           filename, candidates);
}

fn unquote_csv_field(s: &str) -> String {
    if s.len() >= 2 && s.starts_with('"') && s.ends_with('"') {
        s[1..s.len() - 1].replace("\"\"", "\"")
    } else {
        s.to_string()
    }
}

// corps.csv: addr,prefix_len,name   ("name" may be quoted and contain commas)
fn parse_corp_line(line: &str) -> Result<(u128, u32, String), String> {
    let mut parts = line.splitn(3, ',');
    let addr: u128 = parts.next().ok_or("missing addr")?
        .trim().parse().map_err(|e| format!("bad addr: {}", e))?;
    let prefix_len: u32 = parts.next().ok_or("missing prefix_len")?
        .trim().parse().map_err(|e| format!("bad prefix_len: {}", e))?;
    let name = unquote_csv_field(parts.next().ok_or("missing name")?);
    Ok((addr, prefix_len, name))
}

// locations.csv: addr,prefix_len,country,city   ("city" may be quoted and contain commas)
fn parse_location_line(line: &str) -> Result<(u128, u32, String, String), String> {
    let mut parts = line.splitn(4, ',');
    let addr: u128 = parts.next().ok_or("missing addr")?
        .trim().parse().map_err(|e| format!("bad addr: {}", e))?;
    let prefix_len: u32 = parts.next().ok_or("missing prefix_len")?
        .trim().parse().map_err(|e| format!("bad prefix_len: {}", e))?;
    let country = unquote_csv_field(parts.next().ok_or("missing country")?);
    let city = unquote_csv_field(parts.next().ok_or("missing city")?);
    Ok((addr, prefix_len, country, city))
}

fn load_corps() -> BTreeMap<u128, Corp> {
    let path = find_ipdata_file("corps.csv");
    let start = Instant::now();
    let file = File::open(&path)
        .unwrap_or_else(|e| panic!("failed to open {}: {}", path.display(), e));
    let mut corps: BTreeMap<u128, Corp> = BTreeMap::new();
    let mut rows = 0usize;
    let mut reader = BufReader::with_capacity(1024 * 1024, file);
    let mut buf = String::new();
    let mut lineno = 0usize;
    while reader.read_line(&mut buf)
        .unwrap_or_else(|e| panic!("failed to read {}: {}", path.display(), e)) > 0 {
        lineno += 1;
        let text = buf.trim_end_matches(&['\n', '\r'][..]);
        if !(lineno == 1 && text.starts_with("addr,")) && !text.is_empty() {
            let (addr, prefix_len, name) = parse_corp_line(text)
                .unwrap_or_else(|e| panic!("{}:{}: {}: {:?}", path.display(), lineno, e, text));
            rows += 1;
            corps.insert(addr, Corp {
                bit_mask: bit_mask(prefix_len, mask_width(addr)),
                name,
            });
        }
        buf.clear();
    }
    report_loaded(&path, rows, start.elapsed());
    corps
}

fn load_locations() -> BTreeMap<u128, Location> {
    let path = find_ipdata_file("locations.csv");
    let start = Instant::now();
    let file = File::open(&path)
        .unwrap_or_else(|e| panic!("failed to open {}: {}", path.display(), e));
    let mut locations: BTreeMap<u128, Location> = BTreeMap::new();
    let mut rows = 0usize;
    let mut reader = BufReader::with_capacity(1024 * 1024, file);
    let mut buf = String::new();
    let mut lineno = 0usize;
    while reader.read_line(&mut buf)
        .unwrap_or_else(|e| panic!("failed to read {}: {}", path.display(), e)) > 0 {
        lineno += 1;
        let text = buf.trim_end_matches(&['\n', '\r'][..]);
        if !(lineno == 1 && text.starts_with("addr,")) && !text.is_empty() {
            let (addr, prefix_len, country, city) = parse_location_line(text)
                .unwrap_or_else(|e| panic!("{}:{}: {}: {:?}", path.display(), lineno, e, text));
            rows += 1;
            locations.insert(addr, Location {
                bit_mask: bit_mask(prefix_len, mask_width(addr)),
                country,
                city,
            });
        }
        buf.clear();
    }
    report_loaded(&path, rows, start.elapsed());
    locations
}

fn bit_mask(bits:u32, width:u32) -> u128 {
  if bits > width {
    panic!("this should never happen");
  }
  ((1u128 << bits) - 1).wrapping_shl(width-bits)
}

fn mask_width(addr_int:u128) -> u32 {
  match addr_int <= 0xFFFFFFFF {
    true => 32,
    false => 128
  }
}

fn same_subnet(addr_int:u128, subnet_int:u128, mask:u128) -> bool {
  addr_int & mask == subnet_int & mask
}

#[cfg(test)]
mod tests {

    use crate::ipdata::*;
    use crate::subnets::addr;

    fn test_data() -> IpData {
        IpData::from_rows(&[
            ("1.0.0.0", 19, "Cloudflare, Inc."),
            ("1.0.128.0", 19, "TOT Public Company Limited"),
            ("8.8.8.0", 24, "Google LLC"),
            ("8.8.9.0", 24, "Other"),
            ("192.0.2.7", 32, "Single Host"),
            ("223.255.254.0", 24, "MARINA BAY SANDS PTE LTD"),
            ("2001:db8::", 32, "Documentation"),
        ], &[
            ("1.0.0.0", 24, "AU", ""),
            ("8.8.8.0", 21, "US", ""),
        ])
    }

    #[test]
    fn test_company() {
        let ipdata = test_data();
        assert_eq!("Google LLC", ipdata.company(&addr("8.8.8.8")).unwrap());
        assert_eq!("Google LLC", ipdata.company(&addr("8.8.8.4")).unwrap());
        assert_eq!("Google LLC", ipdata.company(&addr("8.8.8.0")).unwrap());
        assert_eq!("Google LLC", ipdata.company(&addr("8.8.8.255")).unwrap());
        assert_eq!("Cloudflare, Inc.", ipdata.company(&addr("1.0.0.0")).unwrap());
        assert_eq!(None, ipdata.company(&addr("0.1.0.0")));
        assert_eq!("TOT Public Company Limited", ipdata.company(&addr("1.0.128.3")).unwrap());
        assert_eq!("MARINA BAY SANDS PTE LTD", ipdata.company(&addr("223.255.254.255")).unwrap());
        assert_eq!(None, ipdata.company(&addr("224.0.0.251")));
        assert_eq!(None, ipdata.company(&addr("239.255.255.250")));
        assert_eq!(None, ipdata.company(&addr("223.255.255.0")));
        assert_eq!("Other", ipdata.company(&addr("8.8.9.0")).unwrap());
        assert_eq!("Other", ipdata.company(&addr("8.8.9.255")).unwrap());
        assert_eq!(None, ipdata.company(&addr("8.8.10.1")));
        assert_eq!("Single Host", ipdata.company(&addr("192.0.2.7")).unwrap());
        assert_eq!(None, ipdata.company(&addr("192.0.2.8")));
        assert_eq!("Documentation", ipdata.company(&addr("2001:db8::1")).unwrap());
        assert_eq!(None, ipdata.company(&addr("2001:db9::1")));
    }

    #[test]
    fn test_location() {
        let ipdata = test_data();
        assert_eq!("US", ipdata.cc(&addr("8.8.8.8")));
        assert_eq!("US", ipdata.cc(&addr("8.8.11.8")));
        assert_eq!("AU", ipdata.cc(&addr("1.0.0.5")));
        assert_eq!("?", ipdata.cc(&addr("9.9.9.9")));
    }

    #[test]
    fn test_bit_mask() {
      assert_eq!("0", format!("{:b}", bit_mask(0, 32)));
      assert_eq!("10000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000", format!("{:b}", bit_mask(1, 128)));
      assert_eq!("11111111111111111111111111111111000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000", format!("{:b}", bit_mask(32, 128)));
      assert_eq!("1100", format!("{:b}", bit_mask(2, 4)));
      assert_eq!("11000000", format!("{:b}", bit_mask(2, 8)));
      assert_eq!("11110000", format!("{:b}", bit_mask(4, 8)));
    }

    #[test]
    fn test_mask_width() {
        assert_eq!(32, mask_width(addr_to_int(&addr("8.8.8.8"))));      
        assert_eq!(128, mask_width(addr_to_int(&addr("2001:200:800::"))));      
    }

    #[test]
    fn test_parse_csv_lines() {
        // quoted name containing a comma (real corps.csv row)
        let (addr, prefix_len, name) =
            parse_corp_line("16785408,24,\"QUANTUM DATA COMMUNICATIONS, INC.\"").unwrap();
        assert_eq!(16785408, addr);
        assert_eq!(24, prefix_len);
        assert_eq!("QUANTUM DATA COMMUNICATIONS, INC.", name);

        // doubled quotes inside a quoted field
        let (_, _, name) = parse_corp_line("1,24,\"a \"\"quoted\"\" name\"").unwrap();
        assert_eq!("a \"quoted\" name", name);

        // locations: empty city, and city containing a comma
        let (addr, prefix_len, country, city) =
            parse_location_line("16777472,24,CN,").unwrap();
        assert_eq!(16777472, addr);
        assert_eq!(24, prefix_len);
        assert_eq!("CN", country);
        assert_eq!("", city);

        let (_, _, country, city) =
            parse_location_line("1,24,US,\"Some City, ST\"").unwrap();
        assert_eq!("US", country);
        assert_eq!("Some City, ST", city);
    }
}

#[cfg(test)]
impl IpData {
    // test-only: build from hardcoded rows, no file reads
    pub fn from_rows(corps: &[(&str, u32, &str)], locations: &[(&str, u32, &str, &str)]) -> Self {
        let mut corps_map = BTreeMap::new();
        for (ip, prefix, name) in corps {
            let addr_int = addr_to_int(&ip.parse::<IpAddr>().unwrap());
            corps_map.insert(addr_int, Corp {
                bit_mask: bit_mask(*prefix, mask_width(addr_int)),
                name: name.to_string(),
            });
        }
        let mut loc_map = BTreeMap::new();
        for (ip, prefix, country, city) in locations {
            let addr_int = addr_to_int(&ip.parse::<IpAddr>().unwrap());
            loc_map.insert(addr_int, Location {
                bit_mask: bit_mask(*prefix, mask_width(addr_int)),
                country: country.to_string(),
                city: city.to_string(),
            });
        }
        IpData { corps: corps_map, locations: loc_map }
    }
}
