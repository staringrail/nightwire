@echo off
rem Lets Nightwire hear the Raspberry Pi: UDP ports 47000-47001, only from
rem devices on your own network. Right-click and choose "Run as administrator".
net session >nul 2>&1 || (echo Please right-click this file and choose "Run as administrator". & pause & exit /b 1)
set "EXE=%~dp0nightwire.exe"
if not exist "%EXE%" set "EXE=%~dp0pc\target\release\nightwire.exe"
netsh advfirewall firewall delete rule name="Nightwire (LAN)" >nul 2>&1
netsh advfirewall firewall add rule name="Nightwire (LAN)" dir=in action=allow program="%EXE%" protocol=UDP localport=47000-47001 remoteip=localsubnet profile=any enable=yes
echo Done.
pause
