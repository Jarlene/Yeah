use std::io;
use xai_grok_code::Runtime;

#[tokio::main(flavor = "current_thread")]
async fn main() -> io::Result<()> {
    let mut runtime = Runtime {
        session_dir: std::env::var_os("RLM_SESSION_DIR").map(Into::into),
        ..Default::default()
    };
    for arg in std::env::args().skip(1) {
        match arg.as_str() {
            "--allow-bash" => runtime.allow_bash = true,
            "--allow-files" => runtime.allow_files = true,
            "-h" | "--help" => {
                eprintln!(
                    "Usage: xai-grok-code [--allow-bash] [--allow-files]\nServe JSON lines on stdin/stdout. Enable local access only for trusted clients."
                );
                return Ok(());
            }
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("unknown option: {arg}"),
                ));
            }
        }
    }
    runtime
        .serve(
            tokio::io::BufReader::new(tokio::io::stdin()),
            tokio::io::stdout(),
        )
        .await
}
