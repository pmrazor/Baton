; Only in the installer of "Baton" (scripts/native-packager-config.mjs); goes in front of cargo-packager's
; Install section.
;
; The Tauri app's installer put its Start menu shortcut at Programs\Baton.lnk, cargo-packager's puts it at
; Programs\Baton\Baton.lnk, and it writes both shortcuts again on every update. So when this installs over an
; existing app, the shortcuts stay as they are (they point to the same baton.exe): no second one appears, pinned
; ones keep working, and deleted ones do not come back.
Section KeepShortcuts
  ${If} ${FileExists} "$INSTDIR\${MAINBINARYNAME}.exe"
    StrCpy $AppStartMenuFolder ">" ; what the Start menu page sets for "do not create shortcuts"
    StrCpy $CMDLINE "$CMDLINE /NS" ; the same for passive and silent installs
  ${EndIf}
SectionEnd

; The uninstaller only knows Programs\Baton\Baton.lnk.
Section un.TauriShortcut
  Delete "$SMPROGRAMS\${PRODUCTNAME}.lnk"
SectionEnd
