#!/usr/bin/env bash
# Run the claudash server natively on Windows as a scheduled task that starts
# at boot (and at logon): no Docker, no WSL networking. Works from WSL or Git Bash.
#
#   scripts/windows-service.sh install    build, install, create the boot/logon task, start it,
#                                         turn on .githooks (commit pushes, push of master redeploys)
#   scripts/windows-service.sh update     rebuild, swap the binary, restart (keeps data)
#   scripts/windows-service.sh start|stop|restart|status
#   scripts/windows-service.sh logs       follow the server log (Ctrl-C to stop)
#   scripts/windows-service.sh relay-url URL   point this machine's relay at URL, e.g. a tailnet
#                                         name: enclave.mahi-morpho.ts.net (bare host: http, port 7700)
#   scripts/windows-service.sh uninstall  remove the task (keeps data, config, binary)
#   scripts/windows-service.sh daemon install|start|stop|restart|status|uninstall
#                                         the relay daemon as a logon task in your own session
#                                         (no admin): host stats, the hook queue, and nudges to
#                                         Claude Code sessions when their jobs go wrong
#
# Layout (Windows paths):
#   binary  %USERPROFILE%\.cargo\bin\claudash.exe     (on PATH; hooks use it too)
#   config  %APPDATA%\claudash\claudash.toml           (written once, then yours)
#   relay   %APPDATA%\claudash\relay.toml              (written once, with the ingest token;
#                                                    server = $CLAUDASH_URL, else this machine)
#   data    %LOCALAPPDATA%\claudash\data               (database, tokens.toml)
#   log     %LOCALAPPDATA%\claudash\server.log         (previous run: server.log.1)
#           %LOCALAPPDATA%\claudash\relay-daemon.log   (the relay daemon's)
set -euo pipefail

TASK=claudash
PORT=7700
REPO=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)

ps() { powershell.exe -NoProfile -NonInteractive -Command "$1" | tr -d '\r'; }
if command -v wslpath >/dev/null 2>&1; then
    unix() { wslpath -u "$1"; }
    win() { wslpath -w "$1"; }
else
    unix() { cygpath -u "$1"; }
    win() { cygpath -w "$1"; }
fi

W_LOCAL=$(ps '$env:LOCALAPPDATA')
W_ROAMING=$(ps '$env:APPDATA')
W_PROFILE=$(ps '$env:USERPROFILE')
W_HOME="$W_LOCAL\\claudash"
W_BIN="$W_PROFILE\\.cargo\\bin\\claudash.exe"
W_CONF="$W_ROAMING\\claudash\\claudash.toml"
W_RELAY="$W_ROAMING\\claudash\\relay.toml"
W_DATA="$W_HOME\\data"
W_LOG="$W_HOME\\server.log"
HOME_DIR=$(unix "$W_HOME")
BIN=$(unix "$W_BIN")
CONF=$(unix "$W_CONF")
RELAY=$(unix "$W_RELAY")
DATA=$(unix "$W_DATA")
LOG="$HOME_DIR/server.log"

say() { printf '\033[1m%s\033[0m\n' "$*"; }

build() {
    say "building the web UI…"
    local bun
    bun=$(command -v bun.exe || command -v bun) || { echo "bun not found (needed for core/web/dist)" >&2; exit 1; }
    (cd "$REPO/core/web" && "$bun" install --frozen-lockfile >/dev/null && "$bun" run build >/dev/null)
    # rust-embed reads core/web/dist at compile time but doesn't notice new files.
    touch "$REPO/core/crates/claudash-server/src/ui.rs"
    say "building (release)…"
    (cd "$REPO" && cargo.exe build --release --locked -p claudash)
}

# A running .exe can't be overwritten or deleted on Windows, but it can be
# renamed. Each swap gets its own name (a long job may still run an older
# one); old copies are removed once nothing runs them. Done with Windows'
# own Rename-Item: WSL's file layer refuses to rename a running exe.
install_binary() {
    mkdir -p "$(dirname "$BIN")"
    ps "
\$b = '$W_BIN'
Get-ChildItem \"\$b.old*\" -ErrorAction SilentlyContinue | ForEach-Object { Remove-Item \$_.FullName -Force -ErrorAction SilentlyContinue }
if (Test-Path \$b) { Rename-Item \$b (\"claudash.exe.old-\" + (Get-Date -Format 'yyyyMMddHHmmss')) }
Copy-Item '$(win "$REPO/target/release/claudash.exe")' \$b
"
    say "installed $W_BIN ($("$BIN" --version))"
    local left
    left=$(ps "(Get-ChildItem '$W_BIN.old*' -ErrorAction SilentlyContinue).Count")
    [ "${left:-0}" = 0 ] || say "($left older copies still in use by running jobs; removed on a later update)"
}

lan_ip() {
    ps '(Get-NetIPConfiguration | Where-Object { $_.IPv4DefaultGateway -and $_.NetAdapter.Status -eq "Up" } | Select-Object -First 1).IPv4Address.IPAddress'
}

write_config() {
    if [ -e "$CONF" ]; then
        say "keeping $W_CONF"
        return
    fi
    mkdir -p "$(dirname "$CONF")" "$DATA"
    local ip
    ip=$(lan_ip)
    cat >"$CONF" <<EOF
# claudash server, run by the "$TASK" logon task (scripts/windows-service.sh).
# Restart after editing: scripts/windows-service.sh restart
bind = "0.0.0.0:$PORT"
data_dir = '$W_DATA'
# Links in notifications and MCP replies.
public_url = "http://${ip:-127.0.0.1}:$PORT"
EOF
    say "wrote $W_CONF"
}

register_task() {
    # Starts at boot (and at logon, in case it was stopped), whether or not
    # anyone is logged on. S4U: runs as this user without a stored password,
    # so %APPDATA%/%LOCALAPPDATA% are the same; it only lacks network
    # credentials (shares), which the server doesn't use. Registering an S4U
    # task needs admin, hence the elevated PowerShell (one UAC prompt).
    # The task runs the server itself, which writes its own log (--log-file),
    # so Stop-ScheduledTask stops it: a normal shell can't Stop-Process an
    # S4U task's processes. No time limit, restart on failure.
    # Elevated, it also stops a server left from an older task layout.
    local script
    mkdir -p "$HOME_DIR"
    script=$(mktemp --suffix=.ps1)
    cat >"$script" <<EOF
Stop-ScheduledTask -TaskName '$TASK' -ErrorAction SilentlyContinue
Get-NetTCPConnection -LocalPort $PORT -State Listen -ErrorAction SilentlyContinue |
    ForEach-Object { Stop-Process -Id \$_.OwningProcess -Force -ErrorAction SilentlyContinue }
\$u = "\$env:USERDOMAIN\\\$env:USERNAME"
\$a = New-ScheduledTaskAction -Execute '$W_BIN' -Argument 'serve --config "$W_CONF" --log-file "$W_LOG"' -WorkingDirectory '$W_HOME'
\$t = @((New-ScheduledTaskTrigger -AtStartup), (New-ScheduledTaskTrigger -AtLogOn -User \$u))
\$s = New-ScheduledTaskSettingsSet -ExecutionTimeLimit ([TimeSpan]::Zero) -RestartCount 5 -RestartInterval (New-TimeSpan -Minutes 1) -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -MultipleInstances IgnoreNew -StartWhenAvailable
\$p = New-ScheduledTaskPrincipal -UserId \$u -LogonType S4U -RunLevel Limited
Register-ScheduledTask -TaskName '$TASK' -Action \$a -Trigger \$t -Settings \$s -Principal \$p -Description 'claudash dashboard server (boot + logon)' -Force | Out-Null
EOF
    ps "Start-Process powershell -Verb RunAs -Wait -WindowStyle Hidden -ArgumentList '-NoProfile','-ExecutionPolicy','Bypass','-File','$(win "$script")'"
    rm -f "$script"
    task_current || { say "registering the task failed (UAC declined?)"; return 1; }
    say "task '$TASK' registered: starts at boot and at logon"
}

DAEMON_TASK=claudash-relay
W_DAEMON_LOG="$W_HOME\\relay-daemon.log"

# The relay daemon runs as a logon task in your own session, not at boot
# like the server: Claude Code's session inboxes are pipes in your logon
# session's namespace. A task that runs as yourself needs no admin.
# conhost --headless: no console window; cmd appends its output to the log.
daemon_register() {
    local script
    mkdir -p "$HOME_DIR"
    script=$(mktemp --suffix=.ps1)
    cat >"$script" <<EOF
\$u = "\$env:USERDOMAIN\\\$env:USERNAME"
\$a = New-ScheduledTaskAction -Execute "\$env:WINDIR\\System32\\conhost.exe" -Argument '--headless cmd.exe /d /c ""$W_BIN" relay daemon >> "$W_DAEMON_LOG" 2>&1"' -WorkingDirectory '$W_HOME'
\$t = New-ScheduledTaskTrigger -AtLogOn -User \$u
\$s = New-ScheduledTaskSettingsSet -ExecutionTimeLimit ([TimeSpan]::Zero) -RestartCount 5 -RestartInterval (New-TimeSpan -Minutes 1) -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -MultipleInstances IgnoreNew -StartWhenAvailable
\$p = New-ScheduledTaskPrincipal -UserId \$u -LogonType Interactive -RunLevel Limited
Register-ScheduledTask -TaskName '$DAEMON_TASK' -Action \$a -Trigger \$t -Settings \$s -Principal \$p -Description 'claudash relay daemon (logon)' -Force | Out-Null
EOF
    powershell.exe -NoProfile -NonInteractive -ExecutionPolicy Bypass -File "$(win "$script")" | tr -d '\r'
    rm -f "$script"
    say "task '$DAEMON_TASK' registered: starts at logon (log: $W_DAEMON_LOG)"
}

# Your `claudash relay daemon` processes, as "pid session". Others' (a
# daemon some boot task started in session 0) hide their command line and
# aren't listed.
DAEMON_PIDS="Get-CimInstance Win32_Process -Filter \"Name='claudash.exe'\" | Where-Object { \$_.CommandLine -match 'relay\\s+daemon' }"

daemon_pids() {
    ps "$DAEMON_PIDS | ForEach-Object { '{0} {1}' -f \$_.ProcessId, \$_.SessionId }"
}

# Stopping the task ends only its conhost wrapper; the daemon itself keeps
# running (and holding relay.lock), so it is stopped too, and waited for.
daemon_stop() {
    ps "Stop-ScheduledTask -TaskName '$DAEMON_TASK' -ErrorAction SilentlyContinue"
    ps "$DAEMON_PIDS | ForEach-Object { Stop-Process -Id \$_.ProcessId -Force -ErrorAction SilentlyContinue }"
    for _ in $(seq 20); do
        [ -z "$(daemon_pids)" ] && { say "relay daemon stopped"; return 0; }
        sleep 0.5
    done
    say "a relay daemon is still running: $(daemon_pids | tr '\n' ' ')"
    return 1
}

daemon_start() {
    ps "Start-ScheduledTask -TaskName '$DAEMON_TASK'"
    for _ in $(seq 20); do
        local p
        p=$(daemon_pids)
        [ -n "$p" ] && { say "relay daemon running (pid session: $p)"; return 0; }
        sleep 0.5
    done
    say "the relay daemon didn't start; last log lines:"
    tail -n 5 "$(unix "$W_DAEMON_LOG")" 2>/dev/null | sed 's/\x1b\[[0-9;]*m//g' || true
    return 1
}

daemon_cmd() {
    case "$1" in
    install)
        [ -e "$RELAY" ] || write_relay_config
        daemon_stop >/dev/null || true
        daemon_register
        daemon_start
        ;;
    start) daemon_start ;;
    stop) daemon_stop ;;
    restart) daemon_stop && daemon_start ;;
    status)
        ps "(Get-ScheduledTask -TaskName '$DAEMON_TASK').State" | sed 's/^/task: /'
        daemon_pids | sed 's/^/daemon (pid session): /'
        tail -n 5 "$(unix "$W_DAEMON_LOG")" 2>/dev/null | sed 's/\x1b\[[0-9;]*m//g' || true
        ;;
    uninstall)
        daemon_stop || true
        ps "Unregister-ScheduledTask -TaskName '$DAEMON_TASK' -Confirm:\$false"
        say "task '$DAEMON_TASK' removed"
        ;;
    *)
        echo "usage: $0 daemon install|start|stop|restart|status|uninstall" >&2
        exit 2
        ;;
    esac
}

healthy() { "$BIN" health --url "http://127.0.0.1:$PORT" >/dev/null 2>&1; }

wait_healthy() {
    for _ in $(seq 40); do
        if healthy; then
            "$BIN" health --url "http://127.0.0.1:$PORT"
            return 0
        fi
        sleep 0.5
    done
    say "not healthy after 20 s; last log lines:"
    tail -n 20 "$LOG" 2>/dev/null || true
    return 1
}

start() {
    ps "Start-ScheduledTask -TaskName '$TASK'"
    wait_healthy
}

# Is the task the current layout: S4U, running the server binary itself?
task_current() {
    [ "$(ps "\$t = Get-ScheduledTask -TaskName '$TASK' -ErrorAction SilentlyContinue; \"\$(\$t.Principal.LogonType) \$(\$t.Actions[0].Execute)\"")" = "S4U $W_BIN" ]
}

# Stopping the task stops the server (the task's own process). Fails if
# something still answers on the port: a server this shell can't stop.
stop() {
    ps "Stop-ScheduledTask -TaskName '$TASK'" || true
    for _ in $(seq 20); do
        healthy || return 0
        sleep 0.5
    done
    say "still answering on port $PORT after stopping the task"
    task_current || say "the task is an older layout: run 'scripts/windows-service.sh install' once (one UAC prompt)"
    return 1
}

# The relay config: the server ($CLAUDASH_URL, else this machine) and its ingest token, once.
write_relay_config() {
    if [ -e "$RELAY" ]; then
        say "keeping $W_RELAY"
        return
    fi
    local tokens="$DATA/tokens.toml" tok
    tok=$(awk '/^\[\[ingest\]\]/{f=1;next} f&&/^token/{gsub(/.*= *"|"/,"");print;exit}' "$tokens")
    [ -n "$tok" ] || { say "no ingest token in $tokens"; return 1; }
    mkdir -p "$(dirname "$RELAY")"
    printf 'server = "%s"\ntoken  = "%s"\n' "${CLAUDASH_URL:-http://127.0.0.1:$PORT}" "$tok" >"$RELAY"
    say "wrote $W_RELAY (ingest token from $W_DATA\\tokens.toml)"
}

# Replaces (or adds) the relay's server line; the rest of relay.toml is kept.
relay_url() {
    [ -n "${1:-}" ] || { echo "usage: $0 relay-url URL" >&2; exit 2; }
    [ -e "$RELAY" ] || { say "no $W_RELAY yet: run install first"; return 1; }
    local rest
    rest=$(grep -v '^[[:space:]]*server[[:space:]]*=' "$RELAY" || true)
    printf 'server = "%s"\n%s\n' "$1" "$rest" >"$RELAY"
    say "relay server: $1 (in $W_RELAY; restart a running relay daemon to pick it up)"
}

status() {
    ps "Get-ScheduledTask -TaskName '$TASK' | Get-ScheduledTaskInfo | Select-Object LastRunTime, LastTaskResult, NextRunTime | Format-List | Out-String -Width 120" | sed '/^$/d'
    ps "(Get-ScheduledTask -TaskName '$TASK').State" | sed 's/^/State          : /'
    if healthy; then "$BIN" health --url "http://127.0.0.1:$PORT"; else echo "server: not answering on port $PORT"; fi
}

case "${1:-}" in
install)
    build
    stop 2>/dev/null || true
    install_binary
    write_config
    register_task
    rm -f "$HOME_DIR/run-server.cmd"  # the old launcher
    start
    write_relay_config
    # Commits push, and pushes of master redeploy this server (.githooks).
    git -C "$REPO" config core.hooksPath .githooks
    say "dashboard: http://127.0.0.1:$PORT   log in with the ui = … line of $W_DATA\\tokens.toml"
    ;;
update)
    build
    install_binary
    stop
    start
    ;;
start) start ;;
stop) stop ;;
restart) stop && start ;;
status) status ;;
logs) tail -n 50 -F "$LOG" ;;
relay-url) relay_url "${2:-}" ;;
daemon) daemon_cmd "${2:-}" ;;
uninstall)
    stop
    ps "Unregister-ScheduledTask -TaskName '$TASK' -Confirm:\$false"
    say "task removed; data, config and binary are kept ($W_HOME, $W_ROAMING\\claudash)"
    ;;
*)
    sed -n '2,12p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'
    exit 2
    ;;
esac
