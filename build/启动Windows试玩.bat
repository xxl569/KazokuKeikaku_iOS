@echo off
chcp 65001 >nul
setlocal
title 家族计画 ～追忆～ (Windows 1:1 试玩版)

set "GODOT_EXE=U:\anti\yz\tools\godot\Godot_v4.3-stable_win64.exe"
set "PROJ_DIR=U:\anti\yz\projects\kazoku_keikaku\project"
set "DLL_PATH=%PROJ_DIR%\bin\kazoku_bridge.dll"
set "BYOA_DIR=U:\anti\yz\projects\kazoku_keikaku_BYOA"
set "SAVE_DIR=U:\anti\yz\projects\kazoku_keikaku\saves_win"

if not exist "%GODOT_EXE%" (
    echo [错误] 找不到 Godot 4.3 运行时：%GODOT_EXE%
    pause
    exit /b 1
)
if not exist "%DLL_PATH%" (
    echo [错误] 找不到 Rust 核心动态库：%DLL_PATH%
    pause
    exit /b 1
)
if not exist "%BYOA_DIR%\Archive\ISF" (
    echo [错误] 找不到 BYOA 外置资产目录：%BYOA_DIR%
    pause
    exit /b 1
)

if not exist "%SAVE_DIR%" mkdir "%SAVE_DIR%"
echo 正在启动《家族计画 ～追忆～》Windows 1:1 试玩...
echo 外置资产：%BYOA_DIR%
echo 存档目录：%SAVE_DIR%
"%GODOT_EXE%" --path "%PROJ_DIR%" -- --byoa "%BYOA_DIR%" --save-dir "%SAVE_DIR%" %*
endlocal
