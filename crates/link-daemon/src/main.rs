fn main() -> anyhow::Result<()> {
    link_daemon::main(std::env::args().skip(1))
}
