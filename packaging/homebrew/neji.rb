# Homebrew Formula 模板（可发布至 Ulanxx/homebrew-tap 下的 Formula/neji.rb）
class Neji < Formula
  desc "Local LLM Prompt Cache Prefix Diff, MCP Schema Tax Auditor & Circuit Breaker Proxy"
  homepage "https://github.com/Ulanxx/neji"
  version "0.1.1"
  license "MIT"

  on_macos do
    if Hardware::CPU.arm?
      url "https://github.com/Ulanxx/neji/releases/download/v#{version}/neji-aarch64-apple-darwin.tar.gz"
      sha256 "bb48887477b23c36a46ed0a4bfd8f829e9a8f0f169a07c1446baff68602b05d1"
    else
      url "https://github.com/Ulanxx/neji/releases/download/v#{version}/neji-x86_64-apple-darwin.tar.gz"
      sha256 "88be1340962df9874540c70692ae9f1de429696712abc41177c3691b27a6c892"
    end
  end

  on_linux do
    url "https://github.com/Ulanxx/neji/releases/download/v#{version}/neji-x86_64-unknown-linux-gnu.tar.gz"
    sha256 "8db11686935eddf0feae005675a2147a21a84d03c909b58510c6683f9c4e4d7e"
  end

  def install
    bin.install "neji"
  end

  test do
    assert_match "Neji", shell_output("#{bin}/neji --help")
  end
end
