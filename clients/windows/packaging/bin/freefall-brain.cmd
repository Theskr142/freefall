@echo off
rem freefall-brain.cmd on PATH (public #1105): the installer puts only bin\ on
rem PATH, and the brain launcher sits one folder up, next to brain\. This runs
rem it, so "freefall-brain.cmd" works by name in any new terminal. Arguments
rem go through, e.g. --port 8799.
rem Called by its quoted name from another batch file, %~dp0 here names the
rem caller's folder; inside a called label it names this file's own folder.
rem setlocal keeps HERE out of the caller's variables.
setlocal
call :here
"%HERE%..\freefall-brain.cmd" %*
exit /b
:here
set "HERE=%~dp0"
exit /b
