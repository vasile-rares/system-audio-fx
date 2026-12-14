use clap::Parser;

fn main() -> anyhow::Result<()> {
    sfx_ctl::run(sfx_ctl::Cli::parse(), &mut std::io::stdout())
}
