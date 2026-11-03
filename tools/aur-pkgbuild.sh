#!/usr/bin/env bash
# Writes an AUR package for a release into <out dir>: a PKGBUILD generated from packaging/arch/PKGBUILD. By default
# it builds the release's source tarball (claude-sessions); with --bin it repackages the release's static binary
# tarball (claude-sessions-bin, no build step). Both share package().
# Usage: tools/aur-pkgbuild.sh [--bin] <version, e.g. 0.1.2> <sha256 of the tarball> <out dir>
set -euo pipefail
cd "$(dirname "$0")/.."
bin=0
if [[ ${1:-} == --bin ]]; then
	bin=1
	shift
fi
version=$1 sha256=$2 out=$3
[[ $version =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || { echo "version must look like 0.1.2, got '$version'" >&2; exit 1; }
[[ $sha256 =~ ^[0-9a-f]{64}$ ]] || { echo "not a sha256: '$sha256'" >&2; exit 1; }
mkdir -p "$out"

# Drops the local-build header comment and pkgver() (with its comment), pins pkgver and the checksum, points _src
# and source at the tarball and removes the git makedepend. --bin also renames the package, drops prepare(), build(),
# check() and the build and runtime dependencies (the binary is static), and takes the binary from the tarball.
awk -v version="$version" -v sha256="$sha256" -v bin="$bin" '
	BEGIN { print "# Maintainer: Koen Hendriks <info@koenhendriks.nl>"; print ""; header = 1 }
	header && !/^pkgname=/ { next }
	{ header = 0 }
	/^# Releases are tagged/ || (bin && (/^prepare\(\) \{/ || /^build\(\) \{/ || /^check\(\) \{/)) { skip = 1 }
	skip { if (/^}/) { skip = 0; dropblank = 1 } next }
	dropblank && /^$/ { dropblank = 0; next }
	{ dropblank = 0 }
	/^pkgname=/ && bin { print "pkgname=claude-sessions-bin"; next }
	/^pkgver=/ { print "pkgver=" version; next }
	/^pkgrel=/ { print "pkgrel=1"; next }
	/^pkgdesc=/ && bin { sub(/"$/, " (prebuilt static binary)\"") }
	/^license=/ && bin {
		print
		print "provides=(\047claude-sessions\047)"
		print "conflicts=(\047claude-sessions\047)"
		print "options=(\047!debug\047)"
		next
	}
	/^depends=/ && bin { next }
	/^makedepends=/ { if (bin) next; sub(/ \047git\047/, "") }
	/^_src=/ { print (bin ? "_src=\"claude-sessions-$pkgver-x86_64-linux\"" : "_src=\"$pkgname-$pkgver\""); next }
	/^source=/ {
		if (bin) print "source=(\"$url/releases/download/v$pkgver/$_src.tar.gz\")"
		else print "source=(\"$url/releases/download/v$pkgver/$pkgname-$pkgver.tar.gz\")"
		next
	}
	/^sha256sums=/ { print "sha256sums=(\047" sha256 "\047)"; next }
	/^\tlocal bin=/ && bin { print "\tlocal bin=\"claude-sessions\""; next }
	{ print }
' packaging/arch/PKGBUILD >"$out/PKGBUILD"

check() { grep -q "$1" "$out/PKGBUILD" && { echo "$2 survived the conversion" >&2; exit 1; }; return 0; }
check '^pkgver()' 'pkgver()'
check 'git+file' 'the local source'
check "'git'" 'the git makedepend'
if ((bin)); then
	check '^build()' 'build()'
	check '^depends=' 'depends='
	check 'target/release' 'the cargo output path'
	grep -q '^provides=' "$out/PKGBUILD" || { echo "provides= missing" >&2; exit 1; }
fi
exit 0
