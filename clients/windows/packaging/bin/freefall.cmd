@echo off
rem freefall on PATH: two commands of the installed copy, by name:
rem   freefall speech-model install whisper:small
rem   freefall doctor
rem Nothing else of the command line is offered here, so nothing started by
rem this name clicks or types. Not the Start menu launcher freefall.cmd one
rem folder up. -I: isolated, as in freefall-brain.cmd.
if /i "%~1"=="speech-model" goto run
if /i "%~1"=="doctor" goto run
echo The installed freefall command has two parts:
echo   freefall speech-model install whisper:small
echo   freefall doctor
echo For tasks, open Freefall from the Start menu.
exit /b 2

:run
"%~dp0..\brain\python\python.exe" -I -B -m freefall.cli %*
