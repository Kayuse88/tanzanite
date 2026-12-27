fn main() {
    assert!(std::env::current_dir().unwrap().ends_with("worker"));
    assert!(std::env::var_os("TANZANITE_BUNDLED_CLI").is_none());
    if let Some(path) = std::env::var_os("TANZANITE_DCP_PATH") {
        let dcp = std::path::PathBuf::from(path);
        assert!(dcp.is_absolute() && dcp.is_file());
        std::fs::write("../observed-dcp.txt", dcp.to_str().unwrap()).unwrap();
    }
    println!("Tanzanite bundled worker is running");
    #[cfg(unix)]
    for line in std::io::stdin().lines() {
        println!("received {}", line.unwrap());
    }
    loop {
        std::thread::park();
    }
}
