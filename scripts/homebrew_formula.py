"""Generate a Homebrew formula for the published or locally built arm64 archive."""

import argparse
import hashlib
from pathlib import Path
import re


parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("version")
parser.add_argument("directory", type=Path)
source = parser.add_mutually_exclusive_group(required=True)
source.add_argument("--repository", type=str)
source.add_argument("--local", action="store_true")
args = parser.parse_args()
version = args.version
repository = args.repository or "mishamyrt/omniwm-connect"
if not re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+", version):
    parser.error("Expected a release version such as 0.1.0")
if not re.fullmatch(r"[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+", repository):
    parser.error("Expected owner/repository")

archive = args.directory / f"omniwm-connect_v{version}_darwin_arm64.tar.gz"
digest = hashlib.sha256(archive.read_bytes()).hexdigest()
home = f"https://github.com/{repository}"
url = archive.resolve().as_uri() if args.local else f"{home}/releases/download/v{version}/{archive.name}"

print(f'''class OmniwmConnect < Formula
  desc "Connect Android phones to macOS over KDE Connect"
  homepage "{home}"
  url "{url}"
  version "{version}"
  sha256 "{digest}"

  depends_on arch: :arm64
  depends_on macos: :tahoe

  def install
    libexec.install "omniwm-connect-daemon", "omniwm-connect", "OmniWM Connect.app"
    bin.install_symlink libexec/"omniwm-connect/omniwm-connect"
  end

  service do
    run [opt_libexec/"omniwm-connect-daemon", opt_libexec/"OmniWM Connect.app/Contents/MacOS/omniwm-connect-notify"]
    environment_variables MallocSpaceEfficient: "1"
    keep_alive true
    throttle_interval 15
    error_log_path var/"log/omniwm-connect.log"
  end

  def caveats
    <<~EOS
      Start at login with `brew services start omniwm-connect` without sudo.
      To install the optional OmniWM widget, link this directory into your shell/widgets directory:
        #{{opt_libexec}}/omniwm-connect
    EOS
  end

  test do
    assert_equal version.to_s, shell_output("#{{bin}}/omniwm-connect --version").strip
    assert_path_exists libexec/"omniwm-connect/component.manifest.luau"
    assert_predicate libexec/"omniwm-connect-daemon", :executable?
    system "codesign", "--verify", "--strict", libexec/"OmniWM Connect.app"
  end
end''')
