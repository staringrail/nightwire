@echo off
rem Builds nightwire.exe. Needs Rust (rustup.rs).
cd /d "%~dp0"
rem A running program can't be overwritten, but it can be renamed.
if exist target\release\nightwire.old.exe del /q target\release\nightwire.old.exe >nul 2>&1
if exist target\release\nightwire.exe ren target\release\nightwire.exe nightwire.old.exe
cargo build --release -p nightwire
pause
