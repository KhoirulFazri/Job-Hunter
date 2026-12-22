@echo off
cd /d "%~dp0"
echo Menjalankan Job Hunter Dashboard (Rust)...
if exist "target\release\job-hunter.exe" (
    start "" "http://127.0.0.1:8080"
    "target\release\job-hunter.exe"
) else if exist "target\debug\job-hunter.exe" (
    start "" "http://127.0.0.1:8080"
    "target\debug\job-hunter.exe"
) else (
    echo Binary belum ada, membangun dengan cargo...
    cargo build --release
    start "" "http://127.0.0.1:8080"
    "target\release\job-hunter.exe"
)
pause
