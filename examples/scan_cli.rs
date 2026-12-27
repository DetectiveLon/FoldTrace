//! Developer diagnostic: run the USN scanner without opening the GUI.
//!
//! Usage (from an elevated prompt):
//!   cargo run --release --example scan_cli -- C: D: --hours=24
//!
//! Use it to check that a drive's journal is readable and to compare results
//! with `fsutil usn readjournal`.

#[path = "../src/usn.rs"]
mod usn;

fn human(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    format!("{value:.2} {}", UNITS[unit])
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let hours: i64 = args
        .iter()
        .find_map(|arg| arg.strip_prefix("--hours=")?.parse().ok())
        .unwrap_or(24);
    let wanted: Vec<String> = args
        .iter()
        .filter(|arg| !arg.starts_with("--"))
        .map(|arg| arg.trim_end_matches('\\').to_ascii_uppercase())
        .collect();

    let now = chrono::Utc::now().timestamp_millis();
    let drives = usn::list_ntfs_drives();
    if drives.is_empty() {
        println!("No local NTFS drives found.");
        return;
    }

    for drive in drives {
        if !wanted.is_empty() && !wanted.contains(&drive.letter.to_ascii_uppercase()) {
            continue;
        }
        print!(
            "{} ({}) last {}h: ",
            drive.letter,
            if drive.label.is_empty() { "-" } else { &drive.label },
            hours
        );
        match usn::scan_drive(
            &drive,
            now - hours * 3_600_000,
            now,
            &mut |_, _| {},
        ) {
            Ok(result) => {
                let oldest = result
                    .journal_first_ms
                    .and_then(chrono::DateTime::from_timestamp_millis)
                    .map(|date| date.to_rfc3339())
                    .unwrap_or_else(|| "none".to_string());
                println!(
                    "OK files={} total={} new={}({}) grew={}({}) other={}({}) deleted={} locked={} folders={} records={} partial={} journal_first={} scan_ms={}",
                    result.files.len(),
                    human(result.total_bytes),
                    human(result.new_bytes),
                    result.new_files,
                    human(result.grown_bytes),
                    result.grown_files,
                    human(result.other_bytes),
                    result.other_files,
                    result.deleted.len(),
                    result.unreadable_count,
                    result.folders.len(),
                    result.records_read,
                    result.partial,
                    oldest,
                    result.duration_ms
                );
                for folder in result.folders.iter().take(3) {
                    println!(
                        "    folder {:>10} new ({} new, {} changed)  {}",
                        human(folder.new_bytes),
                        folder.new_files,
                        folder.files,
                        folder.folder
                    );
                }
                for file in result.files.iter().take(3) {
                    println!(
                        "    {:>10}  {:<9}  {}",
                        human(file.size),
                        file.kind.label(),
                        file.path
                    );
                }
                for gone in result.deleted.iter().take(3) {
                    println!("    deleted     {gone}");
                }
            }
            Err(error) => println!("ERROR: {error}"),
        }
    }
}
