@echo off
rem Template rendered by deploy/sdtargets/windows.py (ASCII only, CRLF on upload).
rem Extract the source archive into a staging dir and sync into SRC keeping target
rem and preserving mtimes of unchanged files so Cargo reuses incremental artifacts,
rem run the Rust check when TEST=1 (docs/deploy-windows.md section 2; a failure stops
rem before anything is staged), build with the toolchain's real cargo.exe (the rustup
rem shims in .cargo\bin are reparse points that an elevated SSH session cannot execute)
rem and stage the fresh binaries as NAME.new.exe.
rem Each line is parsed on its own, so ERRORLEVEL is the real exit code of the previous line.
chcp 437 >nul 2>&1
setlocal EnableExtensions
set "SD=@SD@"
set "SRC=@SRC@"
set "TC=@TC@"
set "ARCHIVE=@ARCHIVE@"
set "STRIP=@STRIP@"
set "PY=@PY@"
set "TEST=@TEST@"
set "PATH=%TC%;%PATH%"
set "RUSTC=%TC%\rustc.exe"
set "RUSTDOC=%TC%\rustdoc.exe"
if not exist "%TC%\cargo.exe" ( echo NO_CARGO %TC% & exit /b 10 )
if not exist "%ARCHIVE%" ( echo NO_ARCHIVE %ARCHIVE% & exit /b 11 )
if not exist "%SRC%" mkdir "%SRC%"
echo ===EXTRACT===
set "STAGE_SRC=%SRC%\.deploy\src-new"
if exist "%STAGE_SRC%" rd /s /q "%STAGE_SRC%"
mkdir "%STAGE_SRC%"
set "EXTRACTED=0"
where tar.exe >nul 2>&1
if not errorlevel 1 (
  if "%STRIP%"=="0" (
    tar.exe -xf "%ARCHIVE%" -C "%STAGE_SRC%"
  ) else (
    tar.exe -xf "%ARCHIVE%" -C "%STAGE_SRC%" --strip-components=%STRIP%
  )
  if not errorlevel 1 set "EXTRACTED=1"
)
if not "%EXTRACTED%"=="1" (
  powershell -NoProfile -Command "Expand-Archive -LiteralPath '%ARCHIVE%' -DestinationPath '%STAGE_SRC%' -Force"
  if errorlevel 1 ( echo EXTRACT_FAILED & exit /b 12 )
)
if not exist "%STAGE_SRC%\Cargo.toml" ( echo NO_CARGO_TOML & exit /b 13 )
if exist "%PY%" (
  "%PY%" -c "import os,shutil,sys; from pathlib import Path; s,d=Path(sys.argv[1]),Path(sys.argv[2]); keep={'target','.deploy'}; seen=set(); [((d/rel).parent.mkdir(parents=True,exist_ok=True), seen.add(os.path.normcase(str(rel))), (None if (d/rel).is_file() and (d/rel).read_bytes()==p.read_bytes() else shutil.copyfile(p,d/rel))) for p in s.rglob('*') if p.is_file() for rel in [p.relative_to(s)]]; [p.unlink() for p in list(d.rglob('*')) if p.is_file() and p.relative_to(d).parts[0].lower() not in keep and os.path.normcase(str(p.relative_to(d))) not in seen]; [p.rmdir() for p in sorted((x for x in d.rglob('*') if x.is_dir() and x.relative_to(d).parts[0].lower() not in keep), key=lambda x: len(x.parts), reverse=True) if not any(p.iterdir())]" "%STAGE_SRC%" "%SRC%"
  if errorlevel 1 ( echo SYNC_FAILED & exit /b 12 )
) else (
  robocopy "%STAGE_SRC%" "%SRC%" /MIR /XD target .deploy /NFL /NDL /NJH /NJS /NP >nul
  if errorlevel 8 ( echo SYNC_FAILED & exit /b 12 )
)
rd /s /q "%STAGE_SRC%" >nul 2>&1
if not exist "%SRC%\Cargo.toml" ( echo NO_CARGO_TOML & exit /b 13 )
del /q "%ARCHIVE%" >nul 2>&1
echo ===TOOLCHAIN===
"%TC%\cargo.exe" --version
if errorlevel 1 ( echo CARGO_BROKEN & exit /b 14 )
"%RUSTC%" --version
if errorlevel 1 ( echo RUSTC_BROKEN & exit /b 15 )
echo ===TEST===
cd /d "%SRC%"
if not "%TEST%"=="1" ( echo TEST_SKIPPED & goto build )
"%TC%\cargo.exe" check @PKGS@ --all-targets --locked > "%SRC%\.deploy-test.log" 2>&1
set "RC=%ERRORLEVEL%"
call :tail "%SRC%\.deploy-test.log" 40
if not "%RC%"=="0" ( echo TEST_FAILED rc=%RC% log=%SRC%\.deploy-test.log & exit /b 18 )
del /q "%SRC%\.deploy-test.log" >nul 2>&1
echo TEST_OK
:build
echo ===BUILD===
for %%N in (@BINS@) do call :mtime %%N BEFORE
"%TC%\cargo.exe" build --release --locked @PKGS@ @BIN_FLAGS@ > "%SRC%\.deploy-build.log" 2>&1
set "RC=%ERRORLEVEL%"
call :tail "%SRC%\.deploy-build.log" 25
del /q "%SRC%\.deploy-build.log" >nul 2>&1
if not "%RC%"=="0" ( echo BUILD_FAILED rc=%RC% & exit /b 16 )
for %%N in (@BINS@) do call :mtime %%N AFTER
echo ===STAGE===
for %%N in (@BINS@) do call :stage %%N || exit /b 17
echo BUILD_OK
exit /b 0

:tail
if not exist "%~1" exit /b 0
if exist "%PY%" (
  "%PY%" -c "import sys; ls=open(sys.argv[1],errors='replace').read().splitlines(); print('\n'.join(ls[-int(sys.argv[2]):]))" "%~1" %2
  exit /b 0
)
powershell -NoProfile -Command "Get-Content -LiteralPath '%~1' -Tail %2"
exit /b 0

:mtime
if not exist "%SRC%\target\release\%1.exe" ( echo MTIME_%2 %1 0 & exit /b 0 )
if exist "%PY%" (
  for /f "usebackq delims=" %%T in (`"%PY%" -c "import os,sys;print(os.stat(sys.argv[1]).st_mtime_ns)" "%SRC%\target\release\%1.exe"`) do echo MTIME_%2 %1 %%T
  exit /b 0
)
for /f "usebackq delims=" %%T in (`powershell -NoProfile -Command "(Get-Item -LiteralPath '%SRC%\target\release\%1.exe').LastWriteTimeUtc.Ticks"`) do echo MTIME_%2 %1 %%T
exit /b 0

:stage
if not exist "%SRC%\target\release\%1.exe" ( echo NO_EXE %1 & exit /b 1 )
copy /y "%SRC%\target\release\%1.exe" "%SD%\bin\%1.new.exe" >nul
if errorlevel 1 ( echo COPY_FAILED %1 & exit /b 1 )
echo @VERSION@> "%SD%\bin\%1.new.exe.version"
if errorlevel 1 exit /b 1
echo NEW_VERSION %1 @VERSION@
exit /b 0
