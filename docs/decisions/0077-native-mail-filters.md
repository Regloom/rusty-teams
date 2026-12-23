---
status: proposed
date: 2026-12-22
superseded-by:
---

# ADR 0077: Filter the loaded inbox in the native mail preview

## Context

ADR 0032 keeps the native preview optional. Opening a message marks it read, which can make it hard to find again.

## Decision

Filter the loaded mail locally by unread state or attachments. Keep the preview open when the message leaves the filter so the reader can mark it unread again. Show failed updates beside the message. In read-only mode, opening the preview never changes the mailbox.

Extend the optional native view with standard folders, search, drafts and attachments. Use Graph reply and forward drafts so that Exchange chooses the recipients and supplies the quoted body. Keep sending a separate explicit action. For guest organizations, use the home mailbox. Render formatted text and bounded embedded pictures without fetching remote tracking images.

## Consequences

Filter counts describe the loaded rows. The rail shows the server's unread count for the entire inbox. Outlook remains the default for live accounts. The local database caches the first page per standard folder in the home organization, with an 8 MiB body budget per folder. Closing a reply without saving local changes can leave the original server draft in Outlook.
