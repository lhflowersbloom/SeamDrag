@echo off
setlocal
cd /d "%~dp0"
set "PATH=%USERPROFILE%\.cargo\bin;%USERPROFILE%\scoop\apps\mingw\current\bin;%PATH%"
cargo +stable-x86_64-pc-windows-gnu build --manifest-path seamdrag-rs\Cargo.toml --release --target x86_64-pc-windows-gnu
if errorlevel 1 exit /b %errorlevel%
if not exist dist\portable mkdir dist\portable
copy /y seamdrag-rs\target\x86_64-pc-windows-gnu\release\SeamDrag.exe dist\portable\SeamDrag.exe >nul
exit /b %errorlevel%
