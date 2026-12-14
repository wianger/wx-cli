; Windows 安装器。生成：makensis -DVERSION=<版本号> -DEXE=wx.exe -DOUT=wx-setup.exe installer.nsi
!define NAME "wx-cli"
!define DATA_DIR "$PROFILE\.wx-cli"
!define REG "Software\Microsoft\Windows\CurrentVersion\Uninstall\${NAME}"

Unicode true
Name "${NAME}"
OutFile "${OUT}"
InstallDir "$LOCALAPPDATA\Programs\${NAME}"
RequestExecutionLevel user
ManifestDPIAware true
SetCompressor /SOLID lzma

!include MUI2.nsh
!include WinMessages.nsh
!define MUI_FINISHPAGE_NOAUTOCLOSE
!define MUI_UNCONFIRMPAGE_TEXT_TOP "将删除 wx 程序，以及本机的配置和密钥。微信自己的数据不受影响。"
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "SimpChinese"

; 在用户 PATH 里加上或去掉安装目录。保留 %变量%，其他项不动
!macro SetPath EXPR
  System::Call 'kernel32::SetEnvironmentVariable(t "WX_DIR", t "$INSTDIR")'
  nsExec::ExecToLog `powershell -NoProfile -Command "$$ErrorActionPreference='Stop'; $$k=[Microsoft.Win32.Registry]::CurrentUser.OpenSubKey('Environment',$$true); $$p=@($$k.GetValue('Path','','DoNotExpandEnvironmentNames') -split ';' | Where-Object {$$_ -and $$_ -ne $$env:WX_DIR}); $$k.SetValue('Path',((${EXPR}) -join ';'),'ExpandString')"`
  Pop $0
  SendMessage ${HWND_BROADCAST} ${WM_SETTINGCHANGE} 0 "STR:Environment" /TIMEOUT=2000
!macroend

; 等 wx.exe 可以删除（可能有 wx 命令正在运行）
!macro RemoveExe ID
  IfFileExists "$INSTDIR\wx.exe" 0 removed_${ID}
  StrCpy $1 0
  retry_${ID}:
    Delete "$INSTDIR\wx.exe"
    IfFileExists "$INSTDIR\wx.exe" 0 removed_${ID}
    Sleep 250
    IntOp $1 $1 + 1
    IntCmp $1 40 0 retry_${ID}
  MessageBox MB_OK|MB_ICONSTOP "wx 还在运行，请关掉后再试。" /SD IDOK
  SetErrorLevel 1
  Abort
  removed_${ID}:
!macroend

Section
  !insertmacro RemoveExe install
  SetOutPath "$INSTDIR"
  File "/oname=wx.exe" "${EXE}"
  WriteUninstaller "$INSTDIR\uninstall.exe"
  !insertmacro SetPath "@($$env:WX_DIR)+$$p"
  WriteRegStr HKCU "${REG}" "DisplayName" "${NAME}"
  WriteRegStr HKCU "${REG}" "DisplayVersion" "${VERSION}"
  WriteRegStr HKCU "${REG}" "Publisher" "wianger"
  WriteRegStr HKCU "${REG}" "UninstallString" '"$INSTDIR\uninstall.exe"'
  WriteRegDWORD HKCU "${REG}" "NoModify" 1
  WriteRegDWORD HKCU "${REG}" "NoRepair" 1
  ; $0 是 SetPath 里 PowerShell 的退出码，0 才是加进 PATH 了
  StrCmp $0 0 path_ok
  MessageBox MB_OK|MB_ICONEXCLAMATION "wx 已安装，但没能把安装目录加进 PATH。请手动把下面的目录加进用户环境变量 Path：$\r$\n$INSTDIR" /SD IDOK
  DetailPrint "没能把 $INSTDIR 加进 PATH，请手动添加。"
  Return
  path_ok:
  DetailPrint "安装完成。重新打开终端，就可以使用 wx。"
SectionEnd

Section Uninstall
  !insertmacro RemoveExe uninstall
  Delete "$INSTDIR\uninstall.exe"
  RMDir "$INSTDIR"
  RMDir /r "${DATA_DIR}"
  !insertmacro SetPath "$$p"
  DeleteRegKey HKCU "${REG}"
SectionEnd
