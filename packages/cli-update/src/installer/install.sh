install_cli() (
    set -efu
    umask 077

    fail() { printf '%s: %s\n' "$product_name" "$*" >&2; exit 1; }
    fetch() { curl -q -fsSL --proto '=https' --proto-redir '=https' --connect-timeout 30 --max-time 1800 "$@"; }
    checksum() (
        if [ "$platform" = apple-darwin ]; then
            sum=$(shasum -a 256 "$1") || exit 1
        else
            sum=$(sha256sum "$1") || exit 1
        fi
        printf '%s\n' "${sum%% *}"
    )
    bundle_receipt() (
        binary_digest=$(checksum "$1/$executable") || exit 1
        printf '{"format":2,"product":"%s","version":"%s","target":"%s","archiveSha256":"%s","binarySha256":"%s"}\n' \
            "$product" "$version" "$target" "$digest" "$binary_digest"
    )
    validate_package() {
        [ -x "$1/$executable" ] || fail "Missing executable in $1."
        if [ "$bundled" = 1 ]; then
            [ -d "$1/share/$product" ] || fail "Missing $product_name resources in $1."
        fi
    }
    matches_retained_release() (
        set +f
        for retained in "$releases"/"$product"-*/"$executable"; do
            if [ -f "$retained" ] && [ ! -L "$retained" ] && [ ! -L "${retained%/*}" ] &&
                cmp -s "$command" "$retained"; then
                exit 0
            fi
        done
        exit 1
    )

    # A bundled product keeps its release folder, with bin/ and share/, and
    # links the command into it; the others copy one executable.
    bundled=0
    case "$product" in
        hub) product_name=Hub; executable=hub ;;
        shield) product_name=Shield; executable=shield ;;
        testrun) product_name=Testrun; executable=bin/testrun; bundled=1 ;;
        workbench) product_name=Workbench; executable=bin/workbench; bundled=1 ;;
        *) printf 'Unsupported Canonic installer.\n' >&2; exit 1 ;;
    esac

    case "$(uname -s)" in
        Darwin) platform=apple-darwin ;;
        Linux) platform=unknown-linux-gnu ;;
        *) fail 'This installer supports macOS and Linux.' ;;
    esac
    case "$(uname -m)" in
        arm64|aarch64) arch=aarch64 ;;
        x86_64|amd64) arch=x86_64 ;;
        *) fail 'This installer supports ARM64 and x64.' ;;
    esac
    if [ "$platform" = apple-darwin ] && [ "$(sysctl -n sysctl.proc_translated 2>/dev/null || true)" = 1 ]; then
        arch=aarch64
    fi
    target=$arch-$platform

    site=https://canonic.sh/$product
    manifest=$(fetch "$site/install-manifest.txt") || fail 'Could not download the release manifest.'
    entry=$(printf '%s\n' "$manifest" | awk -v target="$target" '$1 == target && NF == 3 { print $2, $3 }')
    set -- $entry
    install_page=$site/#install
    [ "$product" != hub ] || install_page=$site/install/
    [ "$#" -eq 2 ] || fail "No verified archive is listed for this host. See $install_page."
    digest=$1
    url=$2
    case "$digest" in *[!0-9a-f]*) fail 'Invalid archive checksum.' ;; esac
    [ "${#digest}" -eq 64 ] || fail 'Invalid archive checksum.'
    name=${url##*/}
    version=${name#"$product"-}
    version=${version%-"$target".tar.gz}
    printf '%s\n' "$version" | grep -Eq '^[0-9]+\.[0-9]+\.[0-9]+$' || fail 'Invalid release version.'
    [ "$url" = "https://github.com/canonic2/canonic/releases/download/$product/v$version/$product-$version-$target.tar.gz" ] ||
        fail 'Unexpected archive location.'

    bin=$HOME/.local/bin
    releases=$HOME/.local/share/$product/releases
    command=$bin/$product
    destination=$releases/${name%.tar.gz}
    updating=@UPDATE_MODE@
    if [ "$updating" = 1 ]; then
        printf 'release %s\n' "$version"
        read -r decision || fail 'Update interrupted.'
        [ "$decision" = install ] || exit 0
    fi
    mkdir -p "$bin" "$releases"
    lock=$releases/.install-lock
    mkdir "$lock" 2>/dev/null || fail "Another install is active or left a lock at $lock."
    work=''
    launcher=''
    cleanup() {
        if [ -n "$work" ]; then
            if [ -e "$work/previous" ] && [ ! -e "$destination" ]; then
                mv "$work/previous" "$destination" || fail "Recover the previous installation from $work/previous."
            fi
            rm -rf "$work"
        fi
        [ -z "$launcher" ] || rm -rf "$launcher"
        rmdir "$lock"
    }
    trap cleanup 0
    trap 'exit 1' HUP INT TERM PIPE
    if [ "$updating" = 1 ]; then
        [ "$command" -ef "$CANONIC_UPDATE_EXE" ] ||
            fail 'Run the command installed by the Canonic installer. Update a manual installation from its archive.'
    fi

    if [ -L "$command" ]; then
        # Earlier Workbench extensions linked the command to their own executable.
        case "$bundled:$product:$(readlink "$command")" in
            "1:$product:$releases/$product"-*/"$executable") ;;
            1:workbench:*/canonic.canonic-workbench-*/server/bin/*/workbench) ;;
            *) fail "Move the existing symlink at $command before installing." ;;
        esac
    elif [ -e "$command" ]; then
        [ "$bundled" = 0 ] && [ -f "$command" ] || fail "Move the existing file at $command before installing."
    fi

    work=$(mktemp -d "$releases/.install.XXXXXX")
    fetch -o "$work/$name" "$url" || fail 'Could not download the release archive.'
    if [ "$updating" = 1 ]; then echo verifying; fi
    actual=$(checksum "$work/$name") || fail 'Could not compute the release archive checksum.'
    [ "$actual" = "$digest" ] || fail 'Archive SHA-256 does not match the release manifest.'
    @VERIFY_RELEASE@
    if [ "$updating" = 1 ]; then echo installing; fi
    tar -xzf "$work/$name" -C "$work"
    package=$work/${name%.tar.gz}
    validate_package "$package"
    if [ "$bundled" = 1 ]; then
        bundle_receipt "$package" >"$package/.canonic-installation.json" ||
            fail "Could not record the verified $product_name executable."
        # Cleanup restores the previous release if replacement fails.
        if [ -e "$destination" ] || [ -L "$destination" ]; then
            mv "$destination" "$work/previous"
        fi
        mv "$package" "$destination"
    fi

    launcher=$(mktemp -d "$bin/.$product.XXXXXX")
    if [ "$bundled" = 0 ]; then
        reported=$(
            "$package/$executable" --version
        ) || fail "The verified $product_name executable could not run on this host. See the installation guide for supported platforms."
        [ "$reported" = "$product $version" ] || fail "The verified $product_name executable reported an unexpected version."
        if [ -e "$command" ] && ! cmp -s "$command" "$package/$executable" && ! matches_retained_release; then
            fail "Move the existing file at $command before installing. It does not match a $product_name release."
        fi
        cp -p "$package/$executable" "$launcher/$product"
        if [ ! -e "$destination" ] && [ ! -L "$destination" ]; then
            mv "$package" "$destination"
        fi
    else
        ln -s "$destination/$executable" "$launcher/$product"
    fi
    mv -f "$launcher/$product" "$command"
    if [ "$product" = hub ]; then
        "$command" __mcp-installation "$command" ||
            fail 'Hub was installed, but could not publish its update receipt. Rerun the installer from https://canonic.sh/hub/install/.'
    fi
    if [ "$product" = shield ]; then
        "$command" mcp serve --publish-installation "$command" >"$launcher/publication.log" 2>&1 || {
            # Releases before MCP worker support exit with a command-line usage error.
            case $? in
                2) ;;
                *) cat "$launcher/publication.log" >&2
                   fail 'Shield was installed, but could not publish its MCP update. Rerun the installer from https://canonic.sh/shield/install/.' ;;
            esac
        }
    fi
    if [ "$updating" = 1 ]; then echo installed; exit 0; fi
    printf 'Installed %s %s at %s\n' "$product_name" "$version" "$command"
    case ":${PATH-}:" in
        *":$bin:"*) ;;
        *) printf 'Add %s to your PATH, or run "%s" --version.\n' "$bin" "$command" ;;
    esac
)

install_cli
