use std::fs::File;
use std::io::{BufRead, BufReader};

#[derive(Debug, Default)]
struct LatencyStats {
    nic_to_userspace: Vec<u64>,
    receipt_to_parse: Vec<u64>,
    parse_to_action: Vec<u64>,
    total_nic_to_action: Vec<u64>,
}

fn main() {
    let mut args = std::env::args();
    args.next();

    let filename = match args.next() {
        Some(file) => {
            println!("{:?}", file);
            file
        }
        None => "outputs.txt".to_string(),
    };
    let file = File::open(filename).expect("Failed to open outputs.txt");
    let reader = BufReader::new(file);

    let mut stats = LatencyStats::default();
    let mut skipped_large = 0;
    let mut skipped_zero = 0;

    for line in reader.lines() {
        let line = line.unwrap();

        // Parse line like: "nic_to_userspace: 191590ns, receipt_to_parse: 11595ns, parse_to_action: 70ns, total_nic_to_action: 203255ns"
        if let Some(parsed) = parse_line(&line) {
            // Skip 0ns measurements (clock sync issues - HW timestamp in future)
            if parsed.0 == 0 || parsed.3 == 0 {
                skipped_zero += 1;
                continue;
            }

            // Skip outliers (e.g., > 1 second suggests clock sync issues)
            if parsed.0 > 1_000_000_000 || parsed.3 > 1_000_000_000 {
                skipped_large += 1;
                continue;
            }

            stats.nic_to_userspace.push(parsed.0);
            stats.receipt_to_parse.push(parsed.1);
            stats.parse_to_action.push(parsed.2);
            stats.total_nic_to_action.push(parsed.3);
        }
    }

    if skipped_zero > 0 || skipped_large > 0 {
        eprintln!("Skipped measurements:");
        eprintln!("  {} with 0ns (clock ahead - sync issue)", skipped_zero);
        eprintln!("  {} with >1s (clock behind - sync issue)", skipped_large);
        eprintln!();
    }

    println!("=== Latency Analysis ===\n");
    println!(
        "Total valid measurements: {}\n",
        stats.nic_to_userspace.len()
    );

    print_stats("NIC to Userspace", &mut stats.nic_to_userspace);
    print_stats("Receipt to Parse", &mut stats.receipt_to_parse);
    print_stats("Parse to Action", &mut stats.parse_to_action);
    print_stats("Total (NIC to Action)", &mut stats.total_nic_to_action);
}

fn parse_line(line: &str) -> Option<(u64, u64, u64, u64)> {
    // Extract numbers from the line
    let parts: Vec<&str> = line.split(", ").collect();
    if parts.len() != 4 {
        return None;
    }

    let nic_to_user = parts[0]
        .split(": ")
        .nth(1)?
        .trim_end_matches("ns")
        .parse()
        .ok()?;
    let receipt_to_parse = parts[1]
        .split(": ")
        .nth(1)?
        .trim_end_matches("ns")
        .parse()
        .ok()?;
    let parse_to_action = parts[2]
        .split(": ")
        .nth(1)?
        .trim_end_matches("ns")
        .parse()
        .ok()?;
    let total = parts[3]
        .split(": ")
        .nth(1)?
        .trim_end_matches("ns")
        .parse()
        .ok()?;

    Some((nic_to_user, receipt_to_parse, parse_to_action, total))
}

fn print_stats(name: &str, data: &mut [u64]) {
    if data.is_empty() {
        println!("{}: No data", name);
        return;
    }

    data.sort_unstable();

    let min = data[0];
    let max = data[data.len() - 1];
    let mean = data.iter().sum::<u64>() / data.len() as u64;
    let median = percentile(data, 50.0);
    let p95 = percentile(data, 95.0);
    let p99 = percentile(data, 99.0);
    let p999 = percentile(data, 99.9);

    println!("{}:", name);
    println!("  Min:    {:>10}ns ({:>8.2}µs)", min, min as f64 / 1000.0);
    println!("  Mean:   {:>10}ns ({:>8.2}µs)", mean, mean as f64 / 1000.0);
    println!(
        "  Median: {:>10}ns ({:>8.2}µs)",
        median,
        median as f64 / 1000.0
    );
    println!("  P95:    {:>10}ns ({:>8.2}µs)", p95, p95 as f64 / 1000.0);
    println!("  P99:    {:>10}ns ({:>8.2}µs)", p99, p99 as f64 / 1000.0);
    println!("  P99.9:  {:>10}ns ({:>8.2}µs)", p999, p999 as f64 / 1000.0);
    println!("  Max:    {:>10}ns ({:>8.2}µs)", max, max as f64 / 1000.0);
    println!();
}

fn percentile(sorted_data: &[u64], p: f64) -> u64 {
    let idx = (p / 100.0 * (sorted_data.len() - 1) as f64).round() as usize;
    sorted_data[idx]
}
