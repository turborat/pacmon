use std::collections::HashSet;
use std::{env, io};
use regex::Regex;

mod pacmon;
mod etc;
mod ui;
mod subnets;
mod resolver;
mod pacdat;
mod pacstream;
mod pcap;
mod ipdata;

fn main() {
    let args: HashSet<String> = env::args().collect();
    // accept both -init and --init
    let has_arg = |a: &str| args.contains(a) || args.contains(&format!("-{a}"));
    if has_arg("-init") {
        match ipdata::init::init(has_arg("-l")) {
            Ok(()) => std::process::exit(0),
            Err(msg) => {
                eprintln!("{}", msg);
                std::process::exit(1);
            }
        }
    }

    if args.contains("-h") {
        help();
    }

    if args.contains("-x") {
        special_processing()
    }

    else {
        check_user();
        pacmon::run(args);
    }
}

fn check_user() {
    match env::var("USER") {
        Ok(username) => if !username.eq("root") {
            eprintln!("pacmon does not cater to the underprivileged");
            std::process::exit(-99);
        }
        Err(_) => {}
    }
}

fn help() {
    println!("options:");
    println!("   -l    create ./pacmon.log");
    println!("   -x    invoke addr_to_int on stdin. see code for details");
    println!("   -init initialize location data from:");
    println!("           GeoLite2-ASN-CSV_<date>.zip (required)");
    println!("           GeoLite2-CITY-CSV_<date>.zip (required)");
    println!("           GeoLite2-COUNTRY-CSV_<date>.zip (optional)");
    println!("   -h    this");
    std::process::exit(0);
}

fn special_processing() {
    let regex = Regex::new("(^[^,]+),(.*)").unwrap();
    let mut status = 0;
    for line in io::stdin().lines() {
        let txt = line.unwrap();
        if let Some(captures) = regex.captures(&txt) {
            let addr = captures.get(1).unwrap().as_str();
            let rest = captures.get(2).unwrap().as_str();
            match subnets::parse_subnet_to_int(addr) {
                Ok(subnet) => {
                    println!("{},{},{}", addr, subnet, rest);
                }
                Err(msg) => {
                    eprintln!("{} - dropping line", msg);
                    status -= 1;
                }
            }
        } else {
            eprintln!("Unknown input [{}] - dropping line", &txt);
            status -= 1;
        }
    }
    std::process::exit(status); 
}
