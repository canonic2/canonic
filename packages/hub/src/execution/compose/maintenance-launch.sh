# Invoked only with literal positional arguments inside the receipted container.
set -f
umask 077
d=$1
budget=$2
shift 2
test -d "$d" || exit 125
mkdir "$d/claim" || exit 125
: >"$d/stdout"
: >"$d/stderr"
if test -e "$d/cancel"; then printf '130\n' >"$d/done"; exit 130; fi
mkfifo "$d/out" "$d/err" || { printf '125\n' >"$d/done"; exit 125; }
(head -c 4194304 >"$d/stdout"; cat >/dev/null) <"$d/out" &
out=$!
(head -c 4194304 >"$d/stderr"; cat >/dev/null) <"$d/err" &
err=$!
timeout --kill-after=5s "$budget" /bin/sh -c '
set -f
d=$1
shift
record() {
    s=$(cat "/proc/$PPID/stat") || exit 125
    s=${s##*) }
    set -- $s
    printf "%s %s\n" "$PPID" "${20}" >"$d/anchor.pending"
    mv "$d/anchor.pending" "$d/anchor"
}
record
test ! -e "$d/cancel" || exit 130
# Stay in the group until every other member has exited, so timeout remains
# its birth-verified anchor and keeps enforcing the deadline on background
# descendants. TERM reaches the command; this supervisor waits for KILL.
trap : TERM
"$@"
code=$?
group=$PPID
while :; do
    alive=false
    set +f
    for p in /proc/[0-9]*/stat; do
        set -f
        case $p in "/proc/$$/stat"|"/proc/$group/stat") continue;; esac
        read -r s 2>/dev/null <"$p" || continue
        s=${s##*) }
        set -- $s
        if test "$3" = "$group" && test "$1" != Z && test "$1" != X; then alive=true; break; fi
    done
    set -f
    test "$alive" = true || exit "$code"
    sleep 1
done
' hub "$d" "$@" >"$d/out" 2>"$d/err"
code=$?
wait "$out"
wait "$err"
printf '%s\n' "$code" >"$d/done.pending"
mv "$d/done.pending" "$d/done"
