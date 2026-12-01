@echo off
rem A double click opens UM-Launcher: a window to name your folders, build and start the title.
rem It is a PowerShell script (scripts\launcher.ps1); there is nothing to build or install for it.
rem Start it the normal way, not as administrator.
start "" "%SystemRoot%\System32\WindowsPowerShell\v1.0\powershell.exe" -NoProfile -ExecutionPolicy Bypass -STA -WindowStyle Hidden -File "%~dp0scripts\launcher.ps1"
