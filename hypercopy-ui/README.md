# HyperCopy

HyperCopy is a Windows file copier with a Rust transfer engine and a Tauri progress window.

## Explorer workflow

1. Copy or cut files in Explorer as usual.
2. At the destination, right-click the folder or its background and choose **Paste with HyperCopy**.
3. Choose Explorer's normal **Paste** any time you want the standard Windows copy behavior.

The HyperCopy menu is registered per user while the clipboard contains filesystem paths. On Windows 11, the menu may be under **Show more options**. The installer starts the clipboard watcher automatically. For a portable setup, keep the `installers` folder beside `HyperCopy.exe`, run `installers/register.bat`, and use `installers/unregister.bat` to remove the watcher and menu.

Explorer **Copy** creates a copy. Explorer **Cut** moves files after each destination copy succeeds. Existing files use the `IfNewer` rule: newer sources replace them, while older or same-time sources are skipped. Hash verification is disabled in the Explorer flow to avoid reading every destination file a second time.

## Development

The Rust workspace is at the repository root; the Tauri frontend and application are in this directory. Run `npm install` here, then use `npm run tauri dev` for development or `npm run tauri build` to package the app. The frontend is vanilla TypeScript and CSS.
