class Tsugi < Formula
  desc "Local-first, AI-powered terminal Git diagnostic and resolution assistant"
  homepage "https://github.com/hassanibnasad/tsugi"
  version "0.4.0"
  license "Apache-2.0"

  on_macos do
    if Hardware::CPU.arm?
      url "https://github.com/hassanibnasad/tsugi/releases/download/v0.4.0/tsugi-macos-arm64.tar.gz"
      sha256 "6d06236ee475c6388111d1ef516b184a833a84bdd04373889c1d9b3bc0135cb6"
    else
      url "https://github.com/hassanibnasad/tsugi/releases/download/v0.4.0/tsugi-macos-x86_64.tar.gz"
      sha256 "61c7d0f95ce7a4b35aec8487aed884991666eb2fbd16ddb6f3eb72ab3aecbc7a"
    end
  end

  on_linux do
    if Hardware::CPU.intel?
      url "https://github.com/hassanibnasad/tsugi/releases/download/v0.4.0/tsugi-linux-x86_64.tar.gz"
      sha256 "95649cb8e939b44f6e794c2834e0b2146d7b9a6223b036500828b0fa174ef971"
    end
  end

  def install
    bin.install "tsugi"
    bin.install "git-tsugi"
  end

  def caveats
    <<~EOS
      Run `tsugi setup` once to download the local AI model (~2 GB) and llama.cpp binaries if needed.
      Tier-0 fixes, `tsugi diagnose`, `tsugi pr-ready`, `tsugi recover`, and `tsugi undo` work immediately.
    EOS
  end

  test do
    assert_match version.to_s, shell_output("#{bin}/tsugi --version")
  end
end
