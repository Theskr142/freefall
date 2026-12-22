@echo off
rem freefall on PATH: the Freefall command line of the installed copy, e.g.
rem   freefall speech-model install whisper:small
rem   freefall doctor
rem Not the Start menu launcher freefall.cmd one folder up, which takes no
rem arguments. -I: isolated, as in freefall-brain.cmd.
"%~dp0..\brain\python\python.exe" -I -B -m freefall.cli %*
