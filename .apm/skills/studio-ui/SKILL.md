---
name: studio-ui
description: How the velesdb studio and panel look and are written. Use when changing or reviewing anything in studio/, adding a screen, a form, a table, a button or a text people see.
---

# Studio

A dense tool for developers who look at data all day. The screen holds data, names and actions.

## Look

- Text is 13 px, a row is 28 px (`--h`). On a phone every target is at least 44 px.
- Colours come from the variables in `studio/app.css`, in both themes. Orange means a person is needed, red means failure, blue means chosen or fine. Green is not used.
- Sections stand edge to edge, divided by lines. A card inside a card, a shadow and a decoration have no place.
- Everything the desktop can do, the phone can do.

## Text

- Use developer words: table, field, migration, session. Labels are one to three words, a button names its result.
- Data explains itself: an explanation line under a title or a field is removed. A person is shown by name or address, a file by name, never by id.
- An error says what to do next and stands under the field it is about.

## Code

- Screens are functions in `studio/screens.js`; the frame and helpers are in `studio/app.js`. There is no build step and no library.
- Markup is made by the tag `html`, which escapes everything put into it. User data in an address goes through `encodeURIComponent`.
- A change asks the server, and the server decides. `can(role)` only hides.
- A form keeps what was typed when an error comes back or the page draws itself again. A button is disabled, and looks it, while the request runs.
- A destructive action names the thing and asks once; the server asks for sudo when it needs it.

## Done

`node --check` passes. You looked at a screenshot of every changed screen, 1440x900 and 390x844, light and dark, empty and with long names, and the console has no errors.
