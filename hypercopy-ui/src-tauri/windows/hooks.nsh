!macro NSIS_HOOK_POSTINSTALL
  # windows-gnu builds load WebView2 through WebView2Loader.dll, which the build
  # places next to the main binary. The MSI bundles it automatically; NSIS does not.
  !searchreplace WEBVIEW2LOADERSRC "${MAINBINARYSRCPATH}" "${MAINBINARYNAME}.exe" "WebView2Loader.dll"
  SetOutPath "$INSTDIR"
  File "${WEBVIEW2LOADERSRC}"

  # Register the background daemon for startup
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "HyperCopyDaemon" "$\"$INSTDIR\HyperCopy.exe$\" --daemon"

  # Launch the daemon immediately
  Exec "$\"$INSTDIR\HyperCopy.exe$\" --daemon"
!macroend

!macro NSIS_HOOK_PREUNINSTALL
  # Remove startup daemon key
  DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "HyperCopyDaemon"

  # Terminate daemon processes so files are not locked (hypercopy-ui.exe is the old name)
  nsExec::Exec 'taskkill /F /IM HyperCopy.exe'
  nsExec::Exec 'taskkill /F /IM hypercopy-ui.exe'

  # Clean up installed DLL
  Delete "$INSTDIR\WebView2Loader.dll"

  # Remove file context menu keys if they existed in previous builds
  DeleteRegKey HKCU "Software\Classes\*\shell\HyperCopy"

  # Remove directory context menu keys
  DeleteRegKey HKCU "Software\Classes\Directory\shell\HyperCopy"

  # Remove directory background context menu keys
  DeleteRegKey HKCU "Software\Classes\Directory\Background\shell\HyperCopy"
!macroend
