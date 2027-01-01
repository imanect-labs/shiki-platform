; Tauri の NSIS（利用者ごとのインストーラー）に足す後片付け。tauri.conf.json の installerHooks。
; 日本語を含むので、このファイルは UTF-8（BOM 付き）で保存する。BOM が無いと makensis が文字化けさせる。

!macro NSIS_HOOK_POSTINSTALL
  ; MSI は、この値が指す所を入れ先にする。残すと、全利用者向けの MSI が利用者のフォルダに入る。
  DeleteRegValue HKCU "${MANUPRODUCTKEY}" ""
  DeleteRegKey /ifempty HKCU "${MANUPRODUCTKEY}"
  DeleteRegKey /ifempty HKCU "${MANUKEY}"
!macroend

!macro NSIS_HOOK_POSTUNINSTALL
  ${If} $UpdateMode <> 1
    ; ログイン時の起動。Run の値は Tauri が消すので、OS が持つ入・切の印を消す。
    DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run" "${PRODUCTNAME}"
    DeleteRegValue HKCU "${MANUPRODUCTKEY}" "Installer Language"
    DeleteRegValue HKCU "${MANUPRODUCTKEY}" ""
    DeleteRegKey /ifempty HKCU "${MANUPRODUCTKEY}"
    DeleteRegKey /ifempty HKCU "${MANUKEY}"
    ; 利用者のデータは、本人が「アプリケーションデータを削除する」を選んだとき（無人では /DELETEAPPDATA）だけ消す。
    ${If} $DeleteAppDataCheckboxState <> 1
    ${AndIf} $PassiveMode <> 1
    ${AndIfNot} ${Silent}
      MessageBox MB_ICONINFORMATION "利用者のデータは残しています。消すときは、次の 2 つのフォルダを削除してください。$\n$\n$APPDATA\${BUNDLEID}$\n$LOCALAPPDATA\${BUNDLEID}" /SD IDOK
    ${EndIf}
  ${EndIf}
!macroend
