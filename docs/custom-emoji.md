# Custom emoji

RustDepot can show custom emoji icons on inline buttons (category icons, verification-status icons). This document explains how the feature works, how to set it up, and how to troubleshoot it.

## How it works

- **Registry.** Imported emoji live in the `custom_emoji` table: `custom_emoji_id` (stored as TEXT, primary key), `set_name`, `fallback_emoji`, `label`, `position`. Only emoji present in this registry can be assigned — the bot rejects invented ids.
- **Import.** An admin enters a sticker set's short name; the bot calls Telegram's `getStickerSet` and stores every sticker's `custom_emoji_id` (plus its plain fallback emoji) in the registry, and remembers the active pack in the `emoji_pack` setting. The set must be accessible to the bot.
- **Assignment is manual.** Icons are assigned by hand to categories (`categories.icon_emoji_id`) and statuses (`statuses.icon_emoji_id`) through the admin panel. There is no automatic logo mapping — importing a pack does not assign anything by itself.
- **Rendering.** Keyboards apply `icon_custom_emoji_id` only when icons are enabled. The Rich Message adapter carries the same verified id as `RichTextCustomEmoji` inside built-in rich buttons (alternative text `▪`); it does not invent ids or maintain a second registry. If Telegram rejects custom emoji (for example missing permissions or invalid ids), the bot detects the error, **disables icons process-wide**, strips the icon ids from the keyboard, and retries once with plain buttons. The user sees the same buttons without icons. Actual rich-client icon rendering requires a manual live check.
- **Re-enabling.** The disable flag is in-memory only: **restarting the bot re-enables icons**. Fix the underlying cause (permissions, invalid ids) before restarting, otherwise the fallback triggers again.
- **Client requirement.** Displaying custom emoji in Telegram clients generally requires **Telegram Premium** on the viewing account. Users without Premium see the plain fallback emoji instead.

## Step-by-step: import the IconsEmoji_JABA pack and assign icons

1. Open `/admin` → **Icons** → **Import sticker set**.
2. Enter the set short name, for example `IconsEmoji_JABA`, and send it. The bot calls `getStickerSet`; on success it reports how many emoji were imported (for example "Imported N emoji from «IconsEmoji_JABA»"). On failure ("Could not import the set") check the short name and that the set is accessible to the bot.
3. Open **Browse registry** to see the imported icons. Each entry shows its label, id, set, and fallback emoji.
4. Optionally **Set label** on each icon (up to 60 characters) so you can recognize them in pickers.
5. Assign icons:
   - For a category: **Categories** → open the category → **Icon** → pick an icon from the registry (or "No icon" to clear).
   - For a status: **Statuses** → open the status → **Icon** → pick an icon.
6. Open the user menu (`/start`) and check that category buttons now show the icons.

## Verifying specific emoji ids

A previously circulated id, `8210864613852446709`, has been assumed by some to be a specific logo. **Do not trust that assumption.** Emoji ids are only meaningful as returned by `getStickerSet` for a specific set. To verify any id:

1. Import the candidate set as described above.
2. Open **Browse registry** and compare the stored ids and fallback emoji with what you expect.
3. Assign only ids you have verified this way; the assign step itself rejects ids that are not in the registry.

## Troubleshooting

- **"Could not import the set."** The short name is wrong, or the bot cannot access the set. Sticker sets used for custom emoji may need to be made accessible to the bot (for example by adding the bot to the set's administrators/allowed bots, depending on how the set was created).
- **Icons never appear / buttons look plain.** Either no pack is imported, no icons are assigned, the viewing client has no Telegram Premium, or Telegram rejected the icons and the bot fell back to plain buttons.
- **Telegram rejected the icons.** The bot logs a warning ("custom emoji disabled: telegram rejected icon_custom_emoji_id") and retries with plain buttons; icons stay disabled process-wide. Fix the cause (permissions, invalid or unassigned ids) and **restart the bot** to re-enable icons.
