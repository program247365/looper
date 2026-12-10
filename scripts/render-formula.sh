#!/usr/bin/env bash
# Render the Homebrew formula for looper with the prebuilt arm64-macOS binary.
# Usage: render-formula.sh <version> <arm64-sha256>

set -euo pipefail

if [[ $# -ne 2 ]]; then
  echo "usage: $0 <version> <arm64-sha256>" >&2
  exit 2
fi

VERSION="$1"
ARM_SHA="$2"

cat <<EOF
class Looper < Formula
  desc "CLI tool that plays a song on loop with a ratatui TUI and FFT visualizer"
  homepage "https://github.com/program247365/looper"
  version "${VERSION}"
  license "MIT"

  on_macos do
    on_arm do
      url "https://github.com/program247365/looper/releases/download/v${VERSION}/looper-aarch64-apple-darwin.tar.gz"
      sha256 "${ARM_SHA}"
    end
  end

  depends_on "ffmpeg"
  depends_on "yt-dlp"

  head do
    url "https://github.com/program247365/looper.git", branch: "main"
    depends_on "rust" => :build
  end

  # looper runs from inside Looper.app so macOS Now Playing (and Raycast's Now
  # Playing widget) see a real app. bin/looper must exec into the bundle — a
  # symlink would leave the process outside it — hence write_exec_script.
  def install
    if build.head?
      system "cargo", "build", "--release", "--locked"
      system "bash", "scripts/bundle-app.sh", "target/release/looper", buildpath, version.to_s
    end
    prefix.install "Looper.app"
    bin.write_exec_script prefix/"Looper.app/Contents/MacOS/looper"
  end

  test do
    assert_match "looper", shell_output("#{bin}/looper --help 2>&1")
  end
end
EOF
