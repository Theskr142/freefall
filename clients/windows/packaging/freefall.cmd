@echo off
rem Freefall (the Start menu entry): start the bundled brain in its own window
rem unless one already answers, then ask for tasks and run each one with the
rem Windows client in its default mode, dry-run: nothing is clicked or typed.
rem No program of its own: cmd.exe runs this, and the brain runs through
rem freefall-brain.cmd (python.exe -I -B).
setlocal EnableExtensions DisableDelayedExpansion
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
if not exist "%CLIENT%" goto no_client
"%CLIENT%" --fake >nul 2>&1
set "CODE=%errorlevel%"
if "%CODE%"=="0" goto ready
rem 3: another Freefall's brain answers and serves only the Freefall that
rem started it. A second brain could not get the port: say so instead.
if "%CODE%"=="3" goto other_freefall
if not "%CODE%"=="1" goto client_failed
rem No brain answers: start one, but only when its files are there. A brain
rem that already answers needs none of them.
set "MISSING=%HERE%freefall-brain.cmd"
if not exist "%MISSING%" goto missing
set "MISSING=%HERE%brain\python\python.exe"
if not exist "%MISSING%" goto missing
rem Exit 1 also means a program holds the brain's port but does not answer
rem as a brain this client can use (another program, or a brain that fails
rem the check or closes the session). A brain started now could not get
rem the port and would close at once, and every probe below would fail:
rem ask the bundled Python whether the brain's address can be bound, as
rem the brain binds it. 0: it is held (in use, or refused: a program that
rem holds 0.0.0.0 exclusively, or a port Windows reserves); 1: it is free
rem (a program on 0.0.0.0 alone does not stop the brain); any other code,
rem a failed check included, starts the brain as before.
"%MISSING%" -I -B -c "import errno, socket, sys; a = ('127.0.0.1', 8765); exec('try:\n socket.socket().bind(a)\nexcept OSError as e:\n sys.exit(e.errno not in (errno.EADDRINUSE, errno.EACCES))'); sys.exit(1)" >nul 2>&1
set "HELD=%errorlevel%"
if "%HELD%"=="0" goto port_taken
rem A fresh 32-byte owner token for the brain started here. The brain reads
rem it once (FREEFALL_OWNER_TOKEN) and every client run below proves it holds
rem the same token and checks the brain's answer before anything is sent, so
rem a program that only holds the port gets nothing (same handshake as the
rem Mac app). The check below waits for that proof, not for any reply.
for /f "delims=" %%t in ('call "%MISSING%" -I -B -c "import secrets; print(secrets.token_hex(32))"') do set "FREEFALL_OWNER_TOKEN=%%t"
if not defined FREEFALL_OWNER_TOKEN goto no_token
set "FREEFALL_OWNER_BRAIN=ws://127.0.0.1:8765/v1/session"
echo Starting the Freefall brain in its own window...
rem --only-named-hosted: a key in the environment alone never picks a hosted
rem safety checker or speech-to-text (as the client's own brain start).
start "Freefall brain" /min "%HERE%freefall-brain.cmd" --only-named-hosted
rem 3 while waiting: another Freefall's brain got the port first (Freefall
rem opened twice at once), so the one started here cannot: say so now.
for /l %%i in (1,1,60) do (
  timeout /t 1 /nobreak >nul
  "%CLIENT%" --fake >nul 2>&1 && goto ready
  if errorlevel 3 if not errorlevel 4 goto other_freefall
)
echo The brain did not answer within a minute. Open the "Freefall brain"
echo window on the taskbar to see why.
pause
exit /b 1

:port_taken
echo Freefall cannot start its brain: port 8765, the brain's port, is held
echo by something that does not answer as a brain this Freefall can use,
echo or Windows reserves it. It may be another program or a Freefall brain
echo left from before. Close it, then start Freefall again. To find it, run
echo   netstat -ano ^| findstr :8765
echo in a terminal: the last number is its process ID in Task Manager. If
echo nothing is listed, see whether Windows reserves the port:
echo   netsh interface ipv4 show excludedportrange protocol=tcp
goto stop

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
"!CLIENT!" --seconds 180 --text "!TASK!"
endlocal
echo.
goto ask
