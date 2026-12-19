class Swarmwatch < Formula
  desc "Menu bar monitor that cleans up after swarms of AI coding agents"
  homepage "https://github.com/RenKoya1/swarmwatch"
  license "MIT"
  head "https://github.com/RenKoya1/swarmwatch.git", branch: "main"

  depends_on "rust" => :build
  depends_on :macos

  def install
    system "cargo", "install", *std_cargo_args
    pkgshare.install "config.example.toml"
  end

  service do
    run [opt_bin/"swarmwatch", "bar"]
    keep_alive successful_exit: false
    process_type :interactive
    log_path var/"log/swarmwatch.log"
    error_log_path var/"log/swarmwatch.log"
  end

  test do
    assert_match "swarmwatch", shell_output("#{bin}/swarmwatch --version")
    assert_match "go", shell_output("#{bin}/swarmwatch should-run --help")
  end
end
