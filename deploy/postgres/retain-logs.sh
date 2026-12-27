#!/bin/bash
# Run as the PostgreSQL OS user on Linux, with the absolute data_directory.
set -euo pipefail
export LC_ALL=C
trap 'echo "PostgreSQL log retention stopped at line $LINENO. Check PGDATA, collector and file ownership." >&2' ERR
limit=$((256 * 1024 * 1024))
now=$(date +%s)
cutoff=$((now - 7 * 86400))

if [[ $# != 1 || $1 != /* || $EUID == 0 ]]; then
    echo 'Run as the cluster owner with one absolute PGDATA path' >&2
    exit 1
fi
cd -P -- "$1"
[[ -O . && -f PG_VERSION && -d bit-api-logs && ! -L bit-api-logs && -O bit-api-logs ]]
cd -P -- bit-api-logs
exec 9<.
flock -n 9 || exit 0

# PostgreSQL atomically publishes the current collector path. Refuse other
# destinations and stop the pass if a rotation races the directory scan.
[[ -f ../current_logfiles && ! -L ../current_logfiles ]]
record=$(<../current_logfiles)
[[ $record =~ ^stderr\ bit-api-logs/(bit-api-[0-9]{8}-[0-9]{6}\.log)$ ]]
active=${BASH_REMATCH[1]}
[[ -f $active && ! -L $active && -O $active ]]

# Match only this collector's ordinary, single-link files. Never follow links.
files=$(find . -maxdepth 1 -regextype posix-extended -type f -links 1 -uid "$EUID" \
    -regex './bit-api-[0-9]{8}-[0-9]{6}\.log' -printf '%T@ %s %D:%i %f\n' | sort -n)
total=0
while read -r _ size _ _; do
    total=$((total + size))
done <<< "$files"

while read -r stamp size id name; do
    [[ $name != "$active" ]] || continue
    mtime=${stamp%.*}
    # Allow writers and just-rotated files a full minute to settle.
    if ((mtime > now - 60 || (total <= limit && mtime >= cutoff))); then
        break
    fi
    [[ $(<../current_logfiles) == "$record" ]] || exit 0
    [[ $(stat -c '%d:%i %s %Y %h' -- "$name") == "$id $size $mtime 1" ]] || exit 0
    unlink -- "$name"
    total=$((total - size))
done <<< "$files"
