fn main() -> anyhow::Result<()> {
    link_session::main(std::env::args().skip(1))
}
