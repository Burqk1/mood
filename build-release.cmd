@echo off
rem Builds the app + the single-file installer -> dist\Muzik-Setup.exe
setlocal
set "ROOT=%~dp0"

echo [1/3] Building app (release)...
cd /d "%ROOT%app" || goto :fail
rem A running instance locks muzik.exe: move it aside (errors ignored).
if exist "target\release\muzik.exe" (
    del /f /q "target\release\muzik.old.exe" >nul 2>&1
    ren "target\release\muzik.exe" "muzik.old.exe" >nul 2>&1
)
cargo build --release || goto :fail

echo [2/3] Building installer (release)...
set "MUZIK_EXE=%ROOT%app\target\release\muzik.exe"
cd /d "%ROOT%installer" || goto :fail
cargo build --release || goto :fail

echo [3/3] Copying to dist...
if not exist "%ROOT%dist" mkdir "%ROOT%dist"
copy /y "%ROOT%installer\target\release\Muzik-Setup.exe" "%ROOT%dist\Muzik-Setup.exe" >nul || goto :fail

echo.
echo Done: %ROOT%dist\Muzik-Setup.exe
endlocal
exit /b 0

:fail
echo.
echo BUILD FAILED
endlocal
exit /b 1
