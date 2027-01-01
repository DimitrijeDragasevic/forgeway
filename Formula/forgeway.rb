class Forgeway < Formula
  desc "Pre-merge runtime verifier and before-vs-after system telemetry X-ray on isolated app and database copies"
  homepage "https://github.com/DimitrijeDragasevic/forgeway"
  version "1.2.0"
  license :cannot_represent

  on_macos do
    if Hardware::CPU.arm?
      url "https://github.com/DimitrijeDragasevic/forgeway/releases/download/v1.2.0/forgeway-aarch64-apple-darwin.tar.gz"
      sha256 "156edc46a8d5f9df31f34b9c2c53b634779a965d87475a37e78534bc7cab655a"
    else
      url "https://github.com/DimitrijeDragasevic/forgeway/releases/download/v1.2.0/forgeway-x86_64-apple-darwin.tar.gz"
      sha256 "3500286d2dad5eba193a8a44a7aa92b0e06411a80022e0a734628497feda7a1d"
    end
  end

  on_linux do
    if Hardware::CPU.arm?
      url "https://github.com/DimitrijeDragasevic/forgeway/releases/download/v1.2.0/forgeway-aarch64-unknown-linux-gnu.tar.gz"
      sha256 "15d4470bd01099177f79e05e47603d631050f0b80788830a3647a01c10c7efcf"
    else
      url "https://github.com/DimitrijeDragasevic/forgeway/releases/download/v1.2.0/forgeway-x86_64-unknown-linux-gnu.tar.gz"
      sha256 "7f4b607ab532dcb24102fab796c8daf7b90e0393a19873ec456f8bdb71767ff3"
    end
  end

  def install
    bin.install "forgeway"
  end

  test do
    assert_match version.to_s.sub(/-.*/, ""), shell_output("#{bin}/forgeway --version")
  end
end
