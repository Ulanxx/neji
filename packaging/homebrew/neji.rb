# Homebrew Formula 模板（可发布至 Ulanxx/homebrew-tap 下的 Formula/neji.rb）
class Neji < Formula
  desc "Local LLM Prompt Cache Prefix Diff, MCP Schema Tax Auditor & Circuit Breaker Proxy"
  homepage "https://github.com/Ulanxx/neji"
  version "0.1.0"
  license "MIT"

  on_macos do
    if Hardware::CPU.arm?
      url "https://github.com/Ulanxx/neji/releases/download/v#{version}/neji-aarch64-apple-darwin.tar.gz"
      sha256 "ae99c3c867f1dbab9896e7ea86edd92149488e4ce866f7c162dc7f3fa055d95f"
    else
      url "https://github.com/Ulanxx/neji/releases/download/v#{version}/neji-x86_64-apple-darwin.tar.gz"
      sha256 "b8416dd7439084f2c98ee9e4ab8d3293927712e12b42d3b86c5ee50746a9bbb"
    end
  end

  on_linux do
    url "https://github.com/Ulanxx/neji/releases/download/v#{version}/neji-x86_64-unknown-linux-gnu.tar.gz"
    sha256 "88eabe9ee93f7928ddbe8afbfff091e16008cc5732f758b3e21dd2304f54e760"
  end

  def install
    bin.install "neji"
  end

  test do
    assert_match "Neji", shell_output("#{bin}/neji --help")
  end
end
