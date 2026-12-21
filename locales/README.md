# Interface translations

The application and installer embed their translations at build time. The desktop and ASIO host share a language setting. Switching languages does not require restarting the audio engine.

## Add a translation

1. Copy the `en` folder to a new folder named after the language tag. Use a short stable code such as `fr` or `pt-BR`. This code is also stored in `Language.txt`.
2. Set `@name` in `app.lang` to the language's native name. Translate values after the first `=`. Keep keys, line breaks (`\n`), null separators (`\0`), file patterns and format arguments intact. Spaces in values are significant. Keep channel and protocol names such as ASIO, WDM, NETWORK and LOOPER unchanged.
3. Translate `setup.isl`, preserving the UTF-8 BOM, section header and placeholders such as `%1`. Translate `setup-info.txt` for the bundled installer and `setup-app.txt` for the app-only installer.
4. Register the language in both branches of `[Languages]` in [AsioLinkRust.iss](../desktop/AsioLinkRust.iss). Use the same code for `Name`, the matching Inno Setup language file, and the translated files in the new folder.
5. Run `cargo check --workspace` and follow the [build guide](../BUILD.md) to test the installer. In **Menu → Language**, check the labels at 32 and 64 channels and switch languages while a second instance is open.

## Validation and selection

Cargo discovers each folder containing `app.lang`. The English catalog defines the required keys. Duplicate, missing or unknown keys and incompatible placeholders stop the build. For formatted messages keep positional arguments in order. Named arguments can be moved.

On first installation, Inno Setup suggests the Windows display language. It tries an exact match, then the primary language, then the first entry in `[Languages]`. Keep English first in both installer variants. Upgrades suggest the previous installation language. The user can change the selection before installing.

The app reads the saved user language first, then the installer preference. It does not detect the Windows language at startup. If neither exists, the original Russian default applies. An unsupported code with no usable alternative falls back to English. Only the language code is persisted, so reordering or adding languages does not change saved preferences.
