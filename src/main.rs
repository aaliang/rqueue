use clap::Parser;
use std::{io, net::IpAddr, num::NonZeroUsize};
use tokio::{net::TcpListener, runtime::Builder};

#[derive(Parser)]
struct Options {
    #[arg(long, default_value = "127.0.0.1")]
    host: IpAddr,
    #[arg(short, long, default_value_t = 6567)]
    port: u16,
    #[arg(short, long)]
    threads: Option<NonZeroUsize>,
    /// Run routing and socket tasks on the same thread, without a worker pool.
    #[arg(long, conflicts_with = "threads")]
    current_thread: bool,
}

fn main() -> io::Result<()> {
    let options = Options::parse();
    let mut runtime = if options.current_thread {
        Builder::new_current_thread()
    } else {
        Builder::new_multi_thread()
    };
    if let Some(n) = options.threads {
        runtime.worker_threads(n.get());
    }
    runtime.enable_all().build()?.block_on(async {
        let listener = TcpListener::bind((options.host, options.port)).await?;
        eprintln!("Listening on {}", listener.local_addr()?);
        rqueue::serve(listener).await
    })
}
