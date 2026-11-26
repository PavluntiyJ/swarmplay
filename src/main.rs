fn main() {
    let mut args = std::env::args().skip(1);
    if matches!(args.next().as_deref(), Some("--version" | "-V")) {
        println!("{} {}", swarmplay::APP_NAME, swarmplay::APP_VERSION);
        return;
    }

    println!(
        "{} {} (Phase 1 scaffold; launcher implementation arrives in Phase 2)",
        swarmplay::APP_NAME,
        swarmplay::APP_VERSION
    );
}
