@echo off
rem Prepares this machine for local voice input in Navak.
rem   1. CMake  - builds whisper.cpp (needed by the whisper-rs crate).
rem   2. LLVM   - provides libclang, which whisper-rs uses to generate its bindings.
rem   3. The whisper "base" model, quantized (Q5_1), checked against its SHA-256.
rem Every step is explained first and runs only after you answer Y. Nothing runs silently.
rem Run it yourself from a normal console: winget may show its own prompts and a UAC window.
rem Use --check for a read-only report. Exit code 0 means both tools and the verified model are present.
setlocal EnableExtensions DisableDelayedExpansion

set "MODEL_FILE=ggml-base-q5_1.bin"
set "MODEL_URL=https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-base-q5_1.bin"
set "MODEL_SIZE=59707625"
set "MODEL_SHA256=422f1ae452ade6f30a004d7e5c6a43195e4433bc370bf23fac9cc591f01a8898"

rem Same rule as Navak itself: NAVAK_HOME moves the data folder, otherwise %LOCALAPPDATA%\Navak.
if defined NAVAK_HOME (
    set "DATA_DIR=%NAVAK_HOME%\data"
) else (
    set "DATA_DIR=%LOCALAPPDATA%\Navak"
)
set "MODELS_DIR=%DATA_DIR%\models"
set "TARGET=%MODELS_DIR%\%MODEL_FILE%"
call :find_cmake
call :find_libclang
if /i "%~1"=="--check" goto check

echo.
echo Navak voice input: tools and model
echo ==================================
echo This script will offer three steps, one at a time:
echo   1. Install CMake with winget          (package Kitware.CMake)
echo   2. Install LLVM with winget           (package LLVM.LLVM, about 400 MB on disk)
echo   3. Download the speech model          (%MODEL_FILE%, %MODEL_SIZE% bytes)
echo      from %MODEL_URL%
echo      into "%MODELS_DIR%"
echo You can skip any step. Press Ctrl+C at any time to stop.
echo.
pause

where winget >nul 2>nul
if errorlevel 1 (
    echo winget was not found. Install "App Installer" from Microsoft Store, or skip steps 1 and 2.
    set "HAVE_WINGET=0"
) else (
    set "HAVE_WINGET=1"
)

rem ---------------------------------------------------------------- 1. CMake
echo.
echo [1/3] CMake
call :report_cmake
if defined CMAKE_EXE goto llvm
if "%HAVE_WINGET%"=="0" goto llvm
echo The next command is:
echo     winget install --id Kitware.CMake --exact --source winget
echo winget will show the package licence and may ask for administrator rights.
choice /C YN /M "Install CMake now"
if errorlevel 2 (
    echo Skipped CMake.
    goto llvm
)
winget install --id Kitware.CMake --exact --source winget
if errorlevel 1 (
    echo CMake installation reported an error. Read the winget output above.
) else (
    echo CMake installed. Open a new console so PATH picks it up.
    call :find_cmake
    if defined CMAKE_EXE call :report_cmake
)
pause

rem ---------------------------------------------------------------- 2. LLVM
:llvm
echo.
echo [2/3] LLVM (libclang)
call :report_libclang
if defined LIBCLANG_DIR goto llvm_done
if "%HAVE_WINGET%"=="0" goto model
echo The next command is:
echo     winget install --id LLVM.LLVM --exact --source winget
echo winget will show the package licence and may ask for administrator rights.
choice /C YN /M "Install LLVM now"
if errorlevel 2 (
    echo Skipped LLVM.
    goto model
)
winget install --id LLVM.LLVM --exact --source winget
if errorlevel 1 (
    echo LLVM installation reported an error. Read the winget output above.
    pause
    goto model
)
echo LLVM installed.
call :find_libclang
call :report_libclang
:llvm_done
pause

rem ---------------------------------------------------------------- 3. Model
:model
echo.
echo [3/3] Speech model
set "PART=%TARGET%.part"
if exist "%TARGET%" (
    echo "%TARGET%" already exists. Checking it...
    call :verify "%TARGET%"
    if not errorlevel 1 (
        echo The model is in place and its SHA-256 matches. Nothing to do.
        goto done
    )
    echo The existing file does not match the expected size or SHA-256.
    choice /C YN /M "Delete it and download again"
    if errorlevel 2 (
        echo Kept the existing file. Navak will refuse to load it until it matches.
        goto done
    )
    del /q "%TARGET%"
)
echo The model will be downloaded with curl.exe:
echo     from %MODEL_URL%
echo     to   "%TARGET%"
echo     size %MODEL_SIZE% bytes
echo After download the size and SHA-256 are checked; a file that does not match is deleted.
choice /C YN /M "Download the model now"
if errorlevel 2 (
    echo Skipped the model.
    goto done
)
if not exist "%MODELS_DIR%" (
    echo Creating folder "%MODELS_DIR%".
    mkdir "%MODELS_DIR%"
    if errorlevel 1 (
        echo Could not create the folder.
        goto done
    )
)
if exist "%PART%" del /q "%PART%"
curl.exe --fail --location --proto =https --output "%PART%" "%MODEL_URL%"
if errorlevel 1 (
    echo Download failed. Removing the partial file.
    if exist "%PART%" del /q "%PART%"
    goto done
)
call :verify "%PART%"
if errorlevel 1 (
    echo The downloaded file does not match the expected size or SHA-256. Deleting it.
    del /q "%PART%"
    goto done
)
move /y "%PART%" "%TARGET%" >nul
echo Model saved to "%TARGET%". SHA-256 matches.
goto done

:find_cmake
for %%F in (cmake.exe) do set "CMAKE_EXE=%%~$PATH:F"
if defined CMAKE_EXE exit /b 0
set "VSWHERE=%ProgramFiles(x86)%\Microsoft Visual Studio\Installer\vswhere.exe"
if not exist "%VSWHERE%" for %%F in (vswhere.exe) do set "VSWHERE=%%~$PATH:F"
if not defined VSWHERE exit /b 0
for /f "delims=" %%F in ('call "%VSWHERE%" -products * -find Common7\IDE\CommonExtensions\Microsoft\CMake\CMake\bin\cmake.exe') do if not defined CMAKE_EXE if exist "%%F" set "CMAKE_EXE=%%~fF"
exit /b 0

:find_libclang
set "LIBCLANG_DLL="
set "LIBCLANG_DIR="
if defined LIBCLANG_PATH (
    if exist "%LIBCLANG_PATH%\libclang.dll" set "LIBCLANG_DLL=%LIBCLANG_PATH%\libclang.dll"
    for %%F in ("%LIBCLANG_PATH%") do if /i "%%~nxF"=="libclang.dll" if exist "%%~fF" set "LIBCLANG_DLL=%%~fF"
)
if not defined LIBCLANG_DLL if exist "%ProgramFiles%\LLVM\bin\libclang.dll" set "LIBCLANG_DLL=%ProgramFiles%\LLVM\bin\libclang.dll"
if not defined LIBCLANG_DLL for %%F in (libclang.dll) do set "LIBCLANG_DLL=%%~$PATH:F"
if defined LIBCLANG_DLL for %%F in ("%LIBCLANG_DLL%") do for %%D in ("%%~dpF.") do set "LIBCLANG_DIR=%%~fD"
exit /b 0

:report_cmake
if defined CMAKE_EXE (
    echo CMake found. For builds in this console use:
    echo     set "CMAKE=%CMAKE_EXE%"
) else (
    echo CMake missing.
)
exit /b 0

:report_libclang
if defined LIBCLANG_DIR (
    echo libclang.dll found. For builds in this console use:
    echo     set "LIBCLANG_PATH=%LIBCLANG_DIR%"
) else (
    echo libclang.dll missing.
)
exit /b 0

:check
call :report_cmake
call :report_libclang
if not exist "%TARGET%" (
    echo Model missing: "%TARGET%"
    exit /b 1
)
call :verify "%TARGET%"
if errorlevel 1 (
    echo Model failed verification: "%TARGET%"
    exit /b 1
)
echo Model verified: "%TARGET%"
if not defined CMAKE_EXE exit /b 1
if not defined LIBCLANG_DIR exit /b 1
exit /b 0

rem Returns 0 when the file at %1 has the expected size and SHA-256.
:verify
set "ACTUAL_SIZE="
for %%A in ("%~1") do set "ACTUAL_SIZE=%%~zA"
if not "%ACTUAL_SIZE%"=="%MODEL_SIZE%" (
    echo   size: expected %MODEL_SIZE%, got %ACTUAL_SIZE%
    exit /b 1
)
set "ACTUAL_SHA="
for /f "skip=1 delims=" %%H in ('certutil -hashfile "%~1" SHA256') do (
    if not defined ACTUAL_SHA set "ACTUAL_SHA=%%H"
)
set "ACTUAL_SHA=%ACTUAL_SHA: =%"
if /i "%ACTUAL_SHA%"=="%MODEL_SHA256%" exit /b 0
echo   sha256: expected %MODEL_SHA256%
echo           got      %ACTUAL_SHA%
exit /b 1

:done
echo.
echo Finished. Summary of what this script does NOT do:
echo   - it does not change environment variables;
echo   - it does not build Navak;
echo   - it does not record or send any audio.
pause
endlocal
