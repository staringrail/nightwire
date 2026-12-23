@echo off
rem Starts Nightwire in the system tray (next to the clock).
cd /d "%~dp0"
rem The download has nightwire.exe next to this file; building it puts it in pc.
set "EXE=%~dp0nightwire.exe"
if not exist "%EXE%" set "EXE=%~dp0pc\target\release\nightwire.exe"
if not exist "%EXE%" goto missing
start "" "%EXE%" %*
exit /b 0

:missing
echo nightwire.exe was not found. Run pc\build.bat first, or use the download from the Releases page.
pause
exit /b 1
