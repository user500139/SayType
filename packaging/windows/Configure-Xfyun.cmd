@echo off
setlocal EnableExtensions DisableDelayedExpansion
if not defined LOCALAPPDATA goto :failed
set "settings=%LOCALAPPDATA%\SayType"
set "credentials=%settings%\xfyun.json"
if exist "%credentials%" goto :edit
if not exist "%settings%\" mkdir "%settings%"
if not exist "%settings%\" goto :failed
copy /-y "%~dp0xfyun.example.json" "%credentials%" <nul >nul
if not exist "%credentials%" goto :failed

:edit
"%SystemRoot%\System32\notepad.exe" "%credentials%"
exit /b %errorlevel%

:failed
echo Could not prepare the settings file. Check the extracted template and local folder permissions.
pause
exit /b 1
