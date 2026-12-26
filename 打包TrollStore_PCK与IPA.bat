@echo off
chcp 65001 >nul
setlocal
cd /d "%~dp0"

set "GODOT_EXE=U:\anti\yz\tools\godot\Godot_v4.3-stable_win64_console.exe"
set "LDID_EXE=U:\anti\yz\tools\ldid.exe"
set "SHELL_ZIP=build\ios\KazokuKeikaku_iOS_Shell.zip"
set "OUT_PCK=build\ios\KazokuKeikaku_iOS.pck"
set "OUT_IPA=build\ios\KazokuKeikaku_iOS_TrollStore.ipa"

if not exist "%SHELL_ZIP%" (
    echo [错误] 缺少母包壳 %SHELL_ZIP%，请先完成一次云端 CI 并解压产物至 build\ios\
    pause
    exit /b 1
)

echo [1/3] 导出最新 iOS PCK...
python tools\package_trollstore_ipa.py export-pck --godot "%GODOT_EXE%" --project project --preset iOS --output "%OUT_PCK%"
if errorlevel 1 exit /b 1

echo [2/3] 3 秒热打包并签名 TrollStore IPA...
python tools\package_trollstore_ipa.py package --app-shell "%SHELL_ZIP%" --pck "%OUT_PCK%" --ldid "%LDID_EXE%" --entitlements Entitlements_TrollStore.plist --output "%OUT_IPA%" --report reports\ipa_report.json
if errorlevel 1 exit /b 1

echo [3/3] 独立验收 IPA...
python tools\package_trollstore_ipa.py verify-ipa --ipa "%OUT_IPA%" --report reports\ipa_report.json
if errorlevel 1 exit /b 1

echo [完成] 已输出: %CD%\%OUT_IPA%
pause
