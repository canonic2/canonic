# Only a matching Linux process birth authorizes a signal. Group absence is
# independently checked; a surviving group member prevents successful completion.
set -f
d=$1
mode=$2
if test "$mode" = cancel; then
    umask 077
    test -d "$d" || mkdir "$d" || exit 125
    touch "$d/cancel" || exit 125
    : >>"$d/stdout"
    : >>"$d/stderr"
    # A command can delete this folder and keep running. Its supervising timeout
    # still names the folder in its arguments, so restore the anchor from there.
    if test ! -f "$d/anchor"; then
        set +f
        for p in /proc/[0-9]*; do
            { c=$(cat "$p/cmdline"); } 2>/dev/null || continue
            case $c in timeout--kill-after=*"hub$d"*) ;; *) continue;; esac
            s=$(cat "$p/stat" 2>/dev/null) || continue
            s=${s##*) }
            set -- $s
            test "$3" = "${p##*/}" || continue
            printf '%s %s\n' "$3" "${20}" >"$d/anchor.restored"
            mv "$d/anchor.restored" "$d/anchor" || exit 125
            break
        done
        set -f
    fi
    # One atomic claim fences a wrapper that has not started, including late
    # daemon delivery after Hub lost the Docker client's response.
    if mkdir "$d/claim" 2>/dev/null && test ! -f "$d/anchor"; then
        printf '130\n' >"$d/done"
    fi
fi
test -d "$d" || { printf 'unknown\n'; exit; }
if test ! -f "$d/anchor"; then
    if test -f "$d/done"; then read -r code <"$d/done"; printf 'done %s\n' "$code";
    else printf 'pending\n'; fi
    exit
fi
read -r pid birth <"$d/anchor"
case "$pid:$birth" in *[!0-9:]*|:*) exit 125;; esac
same() {
    test -r "/proc/$pid/stat" || return 1
    s=$(cat "/proc/$pid/stat") || return 1
    s=${s##*) }
    set -- $s
    test "${20}" = "$birth" && test "$3" = "$pid"
}
if test "$mode" = cancel && same; then
    # TERM once, then allow the next polls to escalate after five seconds.
    if test ! -f "$d/signalled"; then
        date +%s >"$d/signalled"
        kill -TERM "-$pid" 2>/dev/null || :
    else
        read -r at <"$d/signalled"
        now=$(date +%s)
        if test "$((now-at))" -ge 5 && same; then kill -KILL "-$pid" 2>/dev/null || :; fi
    fi
fi
group_alive=false
set +f
for p in /proc/[0-9]*/stat; do
    test -r "$p" || continue
    s=$(cat "$p" 2>/dev/null) || continue
    s=${s##*) }
    set -- $s
    if test "$3" = "$pid" && test "$1" != Z && test "$1" != X; then group_alive=true; break; fi
done
if test "$group_alive" = true; then
    if same; then printf 'running\n'; else printf 'unknown\n'; fi
elif test -f "$d/done"; then
    read -r code <"$d/done"
    printf 'done %s\n' "$code"
else
    printf 'pending\n'
fi
