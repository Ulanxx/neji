# Homebrew Formula 模板（可发布至 Ulanxx/homebrew-tap 下的 Formula/neji.rb）
class Neji < Formula
  desc "Local LLM Prompt Cache Prefix Diff, MCP Schema Tax Auditor & Circuit Breaker Proxy"
  homepage "https://github.com/Ulanxx/neji"
  version "0.1.0"
  license "MIT"

  on_macos do
    if Hardware::CPU.arm?
      url "https://github.com/Ulanxx/neji/releases/download/v#{version}/neji-aarch64-apple-darwin.tar.gz"
      sha256 "REPLACE_WITH_ARM64_SHA256"
    else
      url "https://github.com/Ulanxx/neji/releases/download/v#{version}/neji-x86_64-apple-darwin.tar.gz"
      sha256 "REPLACE_WITH_X86_64_SHA256"
    end
  end

  on_linux do
    url "https://github.com/Ulanxx/neji/releases/download/v#{version}/neji-x86_64-unknown-linux-gnu.tar.gz"
    sha256 "REPLACE_WITH_LINUX_SHA256"
  end

  def install
    bin.install "neji"
  end

  test do
    assert_match "Neji", shell_output("#{bin}/neji --help")
  end
end
