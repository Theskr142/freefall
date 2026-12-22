@echo off
rem Freefall (the Start menu entry): start the bundled brain in its own window
rem unless one already answers, then ask for tasks and run each one with the
rem Windows client in its default mode, dry-run: nothing is clicked or typed.
rem No program of its own: cmd.exe runs this, and the brain runs through
rem freefall-brain.cmd (python.exe -I -B).
setlocal EnableExtensions DisableDelayedExpansion
rem This is an interactive shortcut. Never ignore CLI flags and start
rem a different task with the default provider. Also reject an empty "".
if not "%~1"=="" goto unsupported_args
if not "%1"=="" goto unsupported_args
title Freefall
set "HERE=%~dp0"
set "CLIENT=%HERE%bin\freefall-windows.exe"

echo Windows preview: Freefall plans each task and shows what it would do.
echo It does not click or type yet.
echo.

rem Is a brain answering? --fake: fake backends, so the check installs no
rem input hooks and captures nothing from the screen; without --text it only
rem connects, and exits 0 when the brain answers and 1 when none does. Any
rem other code (2, 4 and up, or negative when Windows cannot load or stops the
rem client) means the client itself failed: stop and say so, never "ready".
rem An ERRORLEVEL variable in the environment would hide the real code.
set "ERRORLEVEL="
rem The owner token of the brain this launcher starts (below). One left in
rem the environment from elsewhere would make the client refuse every brain.
set "FREEFALL_OWNER_TOKEN="
set "FREEFALL_OWNER_BRAIN="
set "BRAIN_URL=ws://127.0.0.1:8765/v1/session"
if not exist "%CLIENT%" goto no_client
"%CLIENT%" --fake >nul 2>&1
set "CODE=%errorlevel%"
if "%CODE%"=="0" goto ready
rem 3: another Freefall's brain answers and serves only the Freefall that
rem started it. A second brain could not get the port: say so instead.
if "%CODE%"=="3" goto other_freefall
if "%CODE%"=="1073751882" goto policy_block
if not "%CODE%"=="1" goto client_failed
rem No brain answers: start one, but only when its files are there. A brain
rem that already answers needs none of them.
set "MISSING=%HERE%freefall-brain.cmd"
if not exist "%MISSING%" goto missing
set "MISSING=%HERE%brain\python\python.exe"
if not exist "%MISSING%" goto missing
rem A fresh 32-byte owner token for the brain started here. The brain reads
rem it once (FREEFALL_OWNER_TOKEN) and every client run below proves it holds
rem the same token and checks the brain's answer before anything is sent, so
rem a program that only holds the port gets nothing (same handshake as the
rem Mac app). The check below waits for that proof, not for any reply.
for /f "delims=" %%t in ('call "%MISSING%" -I -B -c "import secrets; print(secrets.token_hex(32))"') do set "FREEFALL_OWNER_TOKEN=%%t"
if not defined FREEFALL_OWNER_TOKEN goto no_token
rem Exit 1 also means a program holds the brain's port but does not answer
rem as a brain this client can use (another program, or a brain that fails
rem the check or closes the session). The bundled Python looks for a port
rem from 8765 through 8775 that the brain can bind, as the brain binds it:
rem one in use, held exclusively on 0.0.0.0 or reserved by Windows is
rem skipped, and with none of those left any free port will do. The look cannot
rem reserve a port, so the client still proves the owner before any task.
set "BRAIN_PORT="
for /f "delims=" %%p in ('call "%MISSING%" -I -B -m freefall.windows_port') do set "BRAIN_PORT=%%p"
if not defined BRAIN_PORT goto port_failed
if "%BRAIN_PORT%"=="busy" goto port_failed
if not "%BRAIN_PORT%"=="8765" echo Port 8765 is unavailable. Using port %BRAIN_PORT% for this run.
set "BRAIN_URL=ws://127.0.0.1:%BRAIN_PORT%/v1/session"
set "FREEFALL_OWNER_BRAIN=%BRAIN_URL%"
echo Starting the Freefall brain in its own window...
rem --only-named-hosted: a key in the environment alone never picks a hosted
rem safety checker or speech-to-text (as the client's own brain start).
start "Freefall brain" /min "%HERE%freefall-brain.cmd" --only-named-hosted --port %BRAIN_PORT%
rem 3 while waiting: another Freefall's brain got the port first (Freefall
rem opened twice at once), so the one started here cannot: say so now.
for /l %%i in (1,1,60) do (
  timeout /t 1 /nobreak >nul
  "%CLIENT%" --fake --brain "%BRAIN_URL%" >nul 2>&1 && goto ready
  if errorlevel 3 if not errorlevel 4 goto other_freefall
  rem Read the live exit code inside this block without expanding the install path again.
  if errorlevel 1073751882 if not errorlevel 1073751883 goto policy_block
)
echo The brain did not answer within a minute. Open the "Freefall brain"
echo window on the taskbar to see why.
pause
exit /b 1

:port_failed
echo Freefall cannot start its brain: ports 8765 through 8775 are all held
echo by programs that do not answer as a brain this Freefall can use, or
echo Windows reserves them. Close one of them, then start Freefall again.
echo To find them, run
echo   netstat -ano ^| findstr ":876 :877"
echo in a terminal: the last number is a process ID in Task Manager. If
echo nothing is listed, see whether Windows reserves the ports:
echo   netsh interface ipv4 show excludedportrange protocol=tcp
goto stop

:unsupported_args
echo freefall.cmd is the interactive Start menu launcher. It takes no arguments.
echo The run command requires the Python CLI. For a speech model or a check, use
echo   bin\freefall.cmd speech-model install whisper:small
echo   bin\freefall.cmd doctor
echo For the MSI offline demo, use two new terminals and a free port:
echo   freefall-brain.cmd --port 8799 --provider fake:demo --decider local --only-named-hosted
echo Wait for brain listening on 8799 with provider=fake:demo decider=local.
echo If that command exits or reports an error, stop. Otherwise run:
echo   freefall-windows.exe --brain ws://127.0.0.1:8799/v1/session --fake --mode dry-run --text hi
echo Press Ctrl+C in the first terminal to stop the demo.
exit /b 2

:other_freefall
echo Freefall is already running: its brain serves only the Freefall that
echo started it. Close the "Freefall brain" window on the taskbar (and the
echo other Freefall window), then start Freefall again.
goto stop

:no_token
echo Freefall cannot start its brain: the bundled Python made no owner token:
echo   "%MISSING%"
echo Reinstall Freefall to put it back.
goto stop

:no_client
echo Freefall cannot start: the Windows client is missing:
echo   "%CLIENT%"
echo Reinstall Freefall to put it back.
goto stop

:policy_block
echo The Windows client exited with code 1073751882:
echo   "%CLIENT%"
echo Windows App Control, including Smart App Control, may have blocked this file.
echo In Event Viewer, check Applications and Services Logs, Microsoft, Windows,
echo CodeIntegrity, Operational for event 3077 naming this file at launch time.
echo If confirmed, use an approved signed build or contact your administrator.
goto stop

:client_failed
echo Freefall cannot start: the Windows client exited with code %CODE%:
echo   "%CLIENT%"
echo Run that file in a terminal to see the error, or reinstall Freefall.
goto stop

:missing
echo Freefall cannot start its brain: this file is missing:
echo   "%MISSING%"
echo Reinstall Freefall to put it back.
goto stop

:stop
pause
exit /b 1

:ready
echo Freefall is ready. Esc twice stops a task.
echo The brain keeps running in its own window; close that window to stop it.
echo.

:ask
set "TASK="
set /p "TASK=What should Freefall do? "
if not defined TASK goto ask
rem Delayed expansion keeps & | < > ^ in the task as text; quotes are dropped
rem so the task stays one argument.
rem --seconds: the client gives up on a task after 30 s by default, but the
rem brain lets a task run for 120 s (max_seconds). Wait longer than the brain
rem so a long task ends on the brain's own limit, with its message.
setlocal EnableDelayedExpansion
set "TASK=!TASK:"=!"
"!CLIENT!" --seconds 180 --brain "!BRAIN_URL!" --text "!TASK!"
if "!errorlevel!"=="1073751882" (
  endlocal
  goto policy_block
)
endlocal
echo.
goto ask
