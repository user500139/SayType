@echo off
setlocal EnableExtensions DisableDelayedExpansion
pushd "%~dp0" || exit /b 1
".\say-type.exe" --config "config.json"
set "status=%errorlevel%"
popd
exit /b %status%
