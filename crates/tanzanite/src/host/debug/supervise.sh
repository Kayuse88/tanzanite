# Keep the real Rust executable in DCP's process group, with the original
# stdin even when the command runs asynchronously in a non-interactive shell.
marker=$1
shift
exec 3<&0
"$@" <&3 3<&- &
child=$!
exec 3<&-
trap 'kill -TERM "$child" 2>/dev/null; wait "$child"; exit $?' TERM INT
printf '%s' "$child" > "$marker"
wait "$child"
