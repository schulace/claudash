#!/usr/bin/env bash
# Run the claudash server natively on Windows as a logon task: no Docker,
# no WSL networking. Works from WSL or Git Bash.
#
#   scripts/windows-service.sh install    build, install, create the boot/logon task, start it
#   scripts/windows-service.sh update     rebuild, swap the binary, restart (keeps data)
#   scripts/windows-service.sh start|stop|restart|status
#   scripts/windows-service.sh logs       follow the server log (Ctrl-C to stop)
#   scripts/windows-service.sh uninstall  remove the task (keeps data, config, binary)
#
# Layout (Windows paths):
#   binary  %USERPROFILE%\.cargo\bin\claudash.exe     (on PATH; hooks use it too)
#   config  %APPDATA%\claudash\claudash.toml           (written once, then yours)
#   relay   %APPDATA%\claudash\relay.toml              (written once, with the ingest token)
#   data    %LOCALAPPDATA%\claudash\data               (database, tokens.toml)
#   log     %LOCALAPPDATA%\claudash\server.log         (previous run: server.log.1)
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
W_LAUNCHER="$W_HOME\\run-server.cmd"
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
    bun=$(command -v bun.exe || command -v bun) || { echo "bun not found (needed for web/dist)" >&2; exit 1; }
    (cd "$REPO/web" && "$bun" install --frozen-lockfile >/dev/null && "$bun" run build >/dev/null)
    # rust-embed reads web/dist at compile time but doesn't notice new files.
    touch "$REPO/crates/claudash-server/src/ui.rs"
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

write_launcher() {
    mkdir -p "$HOME_DIR"
    # CRLF: it's a .cmd file.
    printf '%s\r\n' \
        '@echo off' \
        'rem Started by the claudash logon task. Keeps the previous log as server.log.1.' \
        "cd /d \"$W_HOME\"" \
        'if exist server.log move /y server.log server.log.1 >nul' \
        "\"$W_BIN\" serve --config \"$W_CONF\" >> server.log 2>&1" \
        >"$(unix "$W_LAUNCHER")"
}

register_task() {
    # Starts at boot (and at logon, in case it was stopped), whether or not
    # anyone is logged on. S4U: runs as this user without a stored password,
    # so %APPDATA%/%LOCALAPPDATA% are the same; it only lacks network
    # credentials (shares), which the server doesn't use. Registering an S4U
    # task needs admin, hence the elevated PowerShell (one UAC prompt).
    # conhost --headless: a console program with no window. No time limit, restart on failure.
    local script
    script=$(mktemp --suffix=.ps1)
    cat >"$script" <<EOF
\$u = "\$env:USERDOMAIN\\\$env:USERNAME"
\$a = New-ScheduledTaskAction -Execute 'conhost.exe' -Argument '--headless cmd.exe /c "$W_LAUNCHER"'
\$t = @((New-ScheduledTaskTrigger -AtStartup), (New-ScheduledTaskTrigger -AtLogOn -User \$u))
\$s = New-ScheduledTaskSettingsSet -ExecutionTimeLimit ([TimeSpan]::Zero) -RestartCount 5 -RestartInterval (New-TimeSpan -Minutes 1) -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -MultipleInstances IgnoreNew -StartWhenAvailable
\$p = New-ScheduledTaskPrincipal -UserId \$u -LogonType S4U -RunLevel Limited
Register-ScheduledTask -TaskName '$TASK' -Action \$a -Trigger \$t -Settings \$s -Principal \$p -Description 'claudash dashboard server (boot + logon)' -Force | Out-Null
EOF
    ps "Start-Process powershell -Verb RunAs -Wait -WindowStyle Hidden -ArgumentList '-NoProfile','-ExecutionPolicy','Bypass','-File','$(win "$script")'"
    rm -f "$script"
    ps "(Get-ScheduledTask -TaskName '$TASK').Principal.LogonType" | grep -q S4U ||
        { say "registering the task failed (UAC declined?)"; return 1; }
    say "task '$TASK' registered: starts at boot and at logon"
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

stop() {
    ps "Stop-ScheduledTask -TaskName '$TASK'" || true
    # Stopping the task ends conhost; make sure the server under it is gone too
    # (only `serve` processes of the installed binary).
    ps "Get-CimInstance Win32_Process -Filter \"Name='claudash.exe'\" |
        Where-Object { \$_.ExecutablePath -in @('$W_BIN', '$W_BIN.old') -and \$_.CommandLine -match '\sserve\s' } |
        ForEach-Object { Stop-Process -Id \$_.ProcessId -Force }" || true
    for _ in $(seq 20); do
        healthy || return 0
        sleep 0.5
    done
}

# The relay config: this machine's server and its ingest token, once.
write_relay_config() {
    if [ -e "$RELAY" ]; then
        say "keeping $W_RELAY"
        return
    fi
    local tokens="$DATA/tokens.toml" tok
    tok=$(awk '/^\[\[ingest\]\]/{f=1;next} f&&/^token/{gsub(/.*= *"|"/,"");print;exit}' "$tokens")
    [ -n "$tok" ] || { say "no ingest token in $tokens"; return 1; }
    mkdir -p "$(dirname "$RELAY")"
    printf 'server = "http://127.0.0.1:%s"\ntoken  = "%s"\n' "$PORT" "$tok" >"$RELAY"
    say "wrote $W_RELAY (ingest token from $W_DATA\\tokens.toml)"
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
    write_launcher
    register_task
    start
    write_relay_config
    say "dashboard: http://127.0.0.1:$PORT   log in with the ui = … line of $W_DATA\\tokens.toml"
    ;;
update)
    build
    install_binary
    write_launcher
    stop
    start
    ;;
start) start ;;
stop) stop ;;
restart) stop && start ;;
status) status ;;
logs) tail -n 50 -F "$LOG" ;;
uninstall)
    stop
    ps "Unregister-ScheduledTask -TaskName '$TASK' -Confirm:\$false"
    say "task removed; data, config and binary are kept ($W_HOME, $W_ROAMING\\claudash)"
    ;;
*)
    sed -n '2,9p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'
    exit 2
    ;;
esac
