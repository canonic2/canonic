#!/bin/sh
# Strict fake Apple tools. No device, simulator, log store or installed Xcode is touched.
set -eu

root=${0%/*}
tool=${0##*/}
plan=
IFS= read -r plan < "$root/apple-plan.json" || :
app="$root/Acme.app"
exe="$app/Acme"

flag() {
    case "$plan" in
        *"\"$1\":true"*) return 0 ;;
        *) return 1 ;;
    esac
}

fail() {
    printf '%s\n' "$1" >&2
    exit 1
}

printf '{"tool":"%s","command":"%s"}\n' "$tool" "${1:-}" >> "$root/apple-commands.jsonl"

if [ "$#" -eq 1 ] && [ "$1" = --version ]; then
    printf '%s' 'xcrun version fixture-1'
    exit 0
fi

if [ "$tool" = apple-ps ]; then
    [ "$#" -eq 4 ] && [ "$1" = -p ] && [ "$2" = 42 ] && [ "$3" = -o ] &&
        [ "$4" = 'pid=,rss=,%cpu=,time=,state=,comm=' ] || fail 'Unexpected ps request'
    printf '42 1024 2.0 0:00.01 S %s\n' "$exe"
    exit 0
fi

if [ "$tool" = codesign ]; then
    [ "$#" -eq 4 ] && [ "$1" = -d ] && [ "$2" = --entitlements ] && [ "$3" = :- ] &&
        [ "$4" = "$exe" ] || fail 'Unexpected codesign operation'
    printf '%s' '<?xml version="1.0"?><plist version="1.0"><dict><key>get-task-allow</key><true/></dict></plist>'
    exit 0
fi

case "${1:-}" in
    simctl)
        ! flag simUnavailable || fail 'Selected simulator unavailable'
        shift
        if [ "$#" -eq 3 ] && [ "$1" = list ] && [ "$2" = devices ] && [ "$3" = --json ]; then
            printf '%s' '{"devices":{"com.apple.CoreSimulator.SimRuntime.iOS-27-0":[{"udid":"ACME","state":"Booted","isAvailable":true}]}}'
        elif [ "$#" -eq 3 ] && [ "$1" = getenv ] && [ "$2" = ACME ] && [ "$3" = SIMULATOR_UDID ]; then
            printf 'ACME\n'
        elif [ "$#" -eq 4 ] && [ "$1" = get_app_container ] && [ "$2" = ACME ] &&
            [ "$3" = com.example.acme ] && [ "$4" = app ]; then
            printf '%s\n' "$app"
        elif [ "$#" -eq 4 ] && [ "$1" = spawn ] && [ "$2" = ACME ] &&
            [ "$3" = launchctl ] && [ "$4" = list ]; then
            printf 'PID Status Label\n42 0 UIKitApplication:com.example.acme[abc]\n99 0 UIKitApplication:com.example.acme.extra[def]\n'
        elif [ "$#" -eq 10 ] && [ "$1" = spawn ] && [ "$2" = ACME ] && [ "$3" = log ] &&
            [ "$4" = show ] && [ "$5" = --style ] && [ "$6" = ndjson ] &&
            [ "$7" = --last ] && [ "$9" = --predicate ]; then
            case "${10}" in
                *'processID == 42'*) ;;
                *) fail 'Wrong log predicate' ;;
            esac
            case "${10}" in
                *'com.example.acme'*) ;;
                *) fail 'Wrong log predicate' ;;
            esac
            printf '{"processID":42,"processImagePath":"%s","eventMessage":"simulator app private-token","timestamp":"2026-11-07 10:30:00.000+0000"}\n' "$exe"
            printf '%s\n' '{"processID":8,"processImagePath":"/usr/libexec/runningboardd","eventMessage":"watchdog com.example.acme"}'
            printf '%s\n' '{"processID":99,"processImagePath":"/Other.app/Other","eventMessage":"private-neighbor"}'
        else
            fail 'Unexpected simctl operation'
        fi
        ;;
    devicectl)
        cmd=
        out=
        found_output=0
        while [ "$#" -gt 0 ]; do
            if [ "$1" = --json-output ]; then
                [ "$#" -eq 4 ] && [ "$3" = --timeout ] ||
                    fail 'Missing bounded private JSON output'
                # The real tool exits 64 for a timeout under five seconds.
                if [ "$4" -lt 5 ]; then
                    printf '%s\n' "Please specify a 'timeout' value of at least 5" >&2
                    exit 64
                fi
                ! flag toolRefused || fail 'Fixture tool refused the request'
                out=$2
                found_output=1
                break
            fi
            if [ -z "$cmd" ]; then
                cmd=$1
            else
                cmd="$cmd $1"
            fi
            shift
        done
        [ "$found_output" -eq 1 ] || fail 'Missing bounded private JSON output'
        case "$cmd" in
            'devicectl list devices')
                locked=false
                ! flag locked || locked=true
                dev_mode=enabled
                ! flag noSupport || dev_mode=disabled
                ddi=true
                ! flag noSupport || ddi=false
                transport=wired
                ! flag network || transport=localNetwork
                pairing=paired
                ! flag untrusted || pairing=unpaired
                printf '{"result":{"devices":[{"hardwareProperties":{"udid":"ACME","platform":"iOS"},"deviceProperties":{"osVersionNumber":"27.0","isLocked":%s,"developerModeStatus":"%s","ddiServicesAvailable":%s},"connectionProperties":{"transportType":"%s","pairingState":"%s"}}]}}' \
                    "$locked" "$dev_mode" "$ddi" "$transport" "$pairing" > "$out"
                ;;
            'devicectl device info apps --device ACME --include-all-apps')
                printf '%s' '{"result":{"apps":[{"bundleIdentifier":"com.example.acme","version":"1.0","bundleVersion":"42","url":"file:///private/var/containers/Bundle/Application/ABC/Acme.app"}]}}' > "$out"
                ;;
            'devicectl device info processes --device ACME')
                ! flag noSupport || fail 'Developer support DDI unavailable'
                printf '%s' '{"result":{"processes":[{"processIdentifier":42,"executable":"file:///private/var/containers/Bundle/Application/ABC/Acme.app/Acme"},{"processIdentifier":99,"executable":"file:///private/var/containers/Bundle/Application/OTHER/Other.app/Other"}]}}' > "$out"
                ;;
            *)
                fail 'Unexpected CoreDevice command'
                ;;
        esac
        ;;
    dwarfdump)
        [ "$#" -eq 3 ] && [ "$2" = --uuid ] || fail 'Unexpected dwarfdump operation'
        [ -r "$3" ] || fail 'Missing symbol file'
        contents=
        IFS= read -r contents < "$3" || :
        case "$contents" in
            *mismatch*) printf 'UUID: BBBBBBBB-BBBB-BBBB-BBBB-BBBBBBBBBBBB (arm64) image\n' ;;
            *) printf 'UUID: AAAAAAAA-BBBB-CCCC-DDDD-EEEEEEEEEEEE (arm64) image\n' ;;
        esac
        ;;
    atos)
        [ "$#" -ge 8 ] && [ "$2" = -arch ] && [ "$3" = arm64 ] && [ "$4" = -o ] &&
            [ "$6" = -l ] && [ "$7" = 0x1000 ] || fail 'Unverified atos invocation'
        shift 7
        for _ in "$@"; do
            printf 'Acme.crashHere() (in Acme) (Main.swift:42)\n'
        done
        ;;
    *)
        fail 'Unexpected Apple tool'
        ;;
esac
