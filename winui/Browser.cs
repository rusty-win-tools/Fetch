using System.Text.Json;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Windows.ApplicationModel.DataTransfer;
using Windows.Storage;
using Windows.Storage.Pickers;

namespace RustyPreview;

public sealed partial class MainWindow
{
    private sealed record Incoming(string Links, int Count, int Existing, string[] Origins, int Insecure);
    private readonly TextBox browserLinks = new()
    {
        Header = "Copied download links", AcceptsReturn = true, MinHeight = 220, MaxHeight = 360,
        PlaceholderText = "Paste a link address or a list, one per line.",
        TextWrapping = TextWrapping.Wrap, IsSpellCheckEnabled = false, IsTextPredictionEnabled = false
    };

    private void BuildBrowser()
    {
        var count = Hint("No links pasted");
        void CountDraft()
        {
            int copied = CountLinks(browserLinks.Text);
            int existing = CountLinks(links.Text);
            count.Text = $"{copied:N0} pasted · {existing:N0} in the draft" +
                (copied + existing > 500 ? " · Split the list before reviewing." : "");
        }
        browserLinks.TextChanged += (_, _) => CountDraft();
        links.TextChanged += (_, _) => CountDraft();
        var commands = RustyUi.Toolbar(ActionButton("Review links", () => StageAsync(null, browserLinks.Text, true), true),
            ActionButton("Import lists…", ImportAsync), ActionButton("Clear", async () =>
            {
                if (!importing && browserLinks.Text.Length > 0 &&
                    await ConfirmAsync("Clear copied links?", "The download draft and queue will not change.", "Clear"))
                    browserLinks.Text = "";
            }));
        var paste = Card(Stack(Hint("Copy a download address from your browser or drop a web link here. Fetch checks addresses offline."),
            browserLinks, count, commands));
        var help = Card(Stack(Heading("Only addresses you choose"),
            Body("Use public direct links, not pages that require signing in. No extension, browser registration, automatic clipboard monitoring, cookies or login details."),
            Heading("Local lists and shortcuts"),
            Body("Choose up to 64 UTF-8 .txt lists or .url files, at most 1 MiB each. A single-address .url handoff is supported. Source files are never changed."),
            RustyUi.Inset(Hint("Up to 500 links including your draft. Fragments are removed. Check private query strings before approval. Full addresses stay in the local queue and history."))));
        help.VerticalAlignment = VerticalAlignment.Top;
        var page = DownloadPage(RustyUi.Pair(paste, help, 750, 1.32));
        AcceptLists(page);
        AddPage("Browser", "\uE774", page);
    }

    private async Task ImportAsync()
    {
        var picker = new FileOpenPicker();
        WinRT.Interop.InitializeWithWindow.Initialize(picker, Hwnd);
        picker.FileTypeFilter.Add(".txt");
        picker.FileTypeFilter.Add(".url");
        var files = await picker.PickMultipleFilesAsync();
        if (files.Count != 0) await ReadListsAsync(files.Select(file => file.Path).ToArray());
    }

    private void AcceptLists(ScrollViewer page)
    {
        static bool Accepts(DataPackageView data) => data.Contains(StandardDataFormats.StorageItems)
            || data.Contains(StandardDataFormats.WebLink) || data.Contains(StandardDataFormats.Text);
        page.AllowDrop = true;
        page.DragOver += (_, args) =>
        {
            if (editing || importing || closing || Reviewing || !Accepts(args.DataView)) return;
            args.AcceptedOperation = DataPackageOperation.Copy;
            args.DragUIOverride.Caption = "Review web links or local .txt and .url files";
            args.Handled = true;
        };
        page.Drop += async (_, args) =>
        {
            var data = args.DataView;
            if (!Accepts(data)) return;
            args.Handled = true;
            var deferral = args.GetDeferral();
            try
            {
                await GuardAsync(async () =>
                {
                    if (data.Contains(StandardDataFormats.StorageItems))
                    {
                        var items = await data.GetStorageItemsAsync();
                        if (items.Any(item => item is not StorageFile || string.IsNullOrEmpty(item.Path)))
                            throw new IOException("Choose local files, not folders or virtual items.");
                        await ReadListsAsync(items.Select(item => item.Path).ToArray());
                        return;
                    }
                    string text = data.Contains(StandardDataFormats.WebLink)
                        ? (await data.GetWebLinkAsync()).OriginalString : await data.GetTextAsync();
                    await StageAsync(null, text);
                });
            }
            finally { deferral.Complete(); }
        };
    }

    private Task ReadListsAsync(string[] paths) => StageAsync(paths, null);

    private async Task StageAsync(string[]? paths, string? text, bool fromBrowserEditor = false)
    {
        if (editing || importing || closing) throw new InvalidOperationException("Wait for the current queue action.");
        if (Reviewing) throw new InvalidOperationException("Choose Edit links on Add links before changing the reviewed batch.");
        importing = true;
        editor.IsEnabled = browserLinks.IsEnabled = false;
        try
        {
            string existing = links.Text;
            var reply = await CallAsync(new { op = paths == null ? "browser" : "import", paths, links = text, existing });
            var draft = reply.Deserialize<Incoming>(JsonSerializerOptions.Web)
                ?? throw new InvalidDataException("No incoming links returned.");
            if (draft.Count + draft.Existing > 1 && (!string.IsNullOrWhiteSpace(name.Text) || !string.IsNullOrWhiteSpace(checksum.Text)))
                throw new InvalidOperationException("Finish the current single-file draft or clear its optional name and checksum before adding multiple links.");
            string message = string.Join("\n", draft.Origins.Take(5)) +
                (draft.Origins.Length > 5 ? $"\n…and {draft.Origins.Length - 5} more sites" : "") +
                (draft.Insecure != 0 ? $"\n{draft.Insecure} unencrypted HTTP link(s)." : "") +
                $"\n\n{draft.Existing} existing link(s) will be kept. This only updates the draft. No requests will be sent.";
            if (!await ConfirmAsync($"Add {draft.Count} link(s) to the draft?", message, "Add to draft")) return;
            if (links.Text != existing) throw new InvalidOperationException("The draft changed. Review the links again.");
            links.Text = existing.Length == 0 ? draft.Links : $"{existing}\r\n{draft.Links}";
            if (fromBrowserEditor) browserLinks.Text = "";
            GoTo(1);
            Notify("Check the draft and destination. Nothing has been queued.");
        }
        finally { editor.IsEnabled = browserLinks.IsEnabled = true; importing = false; }
    }
}
