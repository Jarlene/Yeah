use std::process::ExitCode;

fn main() -> ExitCode {
    let root = xtask::repo_root();
    let command = std::env::args().nth(1).unwrap_or_else(|| "all".to_owned());
    let result = match command.as_str() {
        "all" => xtask::run_all(&root),
        "contract-check" => xtask::contract_check(&root)
            .map(|facts| println!("CTR-190 PASS {facts:?}")),
        "no-latest" => xtask::no_latest_check(&root)
            .map(|()| println!("CTR-193 PASS no unpinned latest reference")),
        "vendor-check" => xtask::vendor_check(&root)
            .map(|()| println!("PKG-020/PKG-023/CTR-092/CTR-194 PASS")),
        "breaking-change" => xtask::run_all(&root)
            .map(|()| println!("PKG-022 PASS no breaking contract drift")),
        other => Err(format!(
            "unknown xtask command {other}; use contract-check|no-latest|vendor-check|breaking-change|all"
        )),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("xtask: {error}");
            ExitCode::FAILURE
        }
    }
}
