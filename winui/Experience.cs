using System.Globalization;
using System.Text.Json;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;
using Windows.Storage;
using Windows.System;

namespace RustyPreview;

public sealed partial class MainWindow
{
    private sealed record Job(ulong Id, string Name, string Path, string Source, string State, string? Error,
        string Hash, bool Verified, ulong Bytes, long? At, long Start, int Retries);
    private sealed record Transfer(ulong Id, string Phase, ulong Bytes, ulong? Total, ulong Speed);
    private sealed record QueueStatus(ulong Revision, bool Paused, string Folder, int Slots, int Limit,
        int Attempts, Job[]? Jobs, Transfer[] Active);
    private sealed record Batch(ulong Token, int Count, string[] Names, string[] Origins, int Insecure, string Folder, bool Paused, string Start);

    private readonly DispatcherTimer queueTimer = new();
    private readonly TextBlock totals = Heading("Reading queue…");
    private readonly TextBlock queueNote = Body("");
    private readonly TextBox links = new()
    {
        Header = "HTTP or HTTPS links, one per line", AcceptsReturn = true, MinHeight = 135, MaxHeight = 245,
        TextWrapping = TextWrapping.Wrap, PlaceholderText = "Paste up to 500 links or drop .txt and .url files for review.",
        IsSpellCheckEnabled = false, IsTextPredictionEnabled = false
    };
    private readonly TextBox name = new() { Header = "Optional file name · one link", MaxLength = 200 };
    private readonly TextBox checksum = new() { Header = "Optional publisher SHA-256 · one link", MaxLength = 64, IsSpellCheckEnabled = false };
    private readonly TextBox schedule = new() { Header = "Local start time", PlaceholderText = "Now or YYYY-MM-DD HH:MM" };
    private readonly TextBlock folder = Body("Choose a local NTFS destination.");
    private readonly TextBlock defaultFolder = Body("No default download folder selected.");
    private readonly TextBlock draftCount = Caption("0 of 500 links");
    private readonly NumberBox slots = Limit("Simultaneous downloads", 1, 8);
    private readonly NumberBox retries = Limit("Retries after network interruptions", 0, 8);
    private readonly NumberBox speed = Limit("KiB/s per transfer · 0 is unlimited", 0, 1_024_000);
    private readonly StackPanel queueCommands = Bar();
    private readonly StackPanel downloads = new() { Spacing = 10 };
    private readonly StackPanel history = new() { Spacing = 10 };
    private readonly ContentControl editor = new() { HorizontalContentAlignment = HorizontalAlignment.Stretch };
    private readonly StackPanel form = new() { Spacing = 12 };
    private readonly StackPanel intakeCommands = Bar();
    private ScrollViewer? intakePage;
    private QueueStatus? status;
    private Job[] jobs = [];
    private string? destination;
    private bool polling, editing, importing, closing, queueUnavailable;
    private event Action? QueueChanged;
    private Action<ulong>? selectDownload;

    private static TextBlock Body(string text) => new() { Text = text, TextWrapping = TextWrapping.Wrap };
    private static NumberBox Limit(string label, int min, int max) => new()
    {
        Header = label, Minimum = min, Maximum = max, SmallChange = 1,
        SpinButtonPlacementMode = NumberBoxSpinButtonPlacementMode.Inline
    };

    private static StackPanel Bar(params UIElement[] buttons)
    {
        var panel = new StackPanel { Spacing = 8, Orientation = Orientation.Horizontal };
        foreach (var button in buttons) panel.Children.Add(button);
        return panel;
    }

    private static ScrollViewer DownloadPage(params UIElement[] items)
    {
        var panel = new StackPanel { Spacing = 12, Padding = new(0, 0, 12, 20) };
        foreach (var item in items) panel.Children.Add(item);
        return new ScrollViewer { Content = panel };
    }

    private static string Bytes(ulong size)
    {
        double value = size;
        foreach (string unit in new[] { "B", "KiB", "MiB", "GiB" })
        {
            if (value < 1024) return $"{value:0.##} {unit}";
            value /= 1024;
        }
        return $"{value:0.##} TiB";
    }

    private bool HasDraft => new[] { links.Text, name.Text, checksum.Text, schedule.Text }.Any(t => !string.IsNullOrWhiteSpace(t));
    private bool Reviewing => editor.Content is Border;
    private bool UnsavedPreferences => status != null && (slots.Value != status.Slots || retries.Value != status.Attempts || speed.Value != status.Limit);

    private void BuildPages()
    {
        CanClosePreviewAsync = CloseDownloadsAsync;
        ReceivePathsAsync = ReadListsAsync;
        queueTimer.Tick += async (_, _) =>
        {
            if (!editing && !polling && !closing) await GuardAsync(RefreshQueueAsync);
        };
        AddAccelerator(VirtualKey.N, VirtualKeyModifiers.Control, () => { GoTo(1); links.Focus(FocusState.Keyboard); });
        BuildList(downloads, false);
        BuildList(history, true);
        var queue = DownloadPage(
            Card(new StackPanel { Spacing = 8, Children = { totals, queueNote, transferChart, queueCommands } }), downloads);
        intakePage = DownloadPage(editor);
        AcceptLists(queue);
        AcceptLists(intakePage);
        AddPage("Downloads", "\uE896", queue, RefreshQueueAsync, ActionButton("Add links", () => { GoTo(1); return Task.CompletedTask; }, true));

        editor.Content = form;
        links.TextChanged += (_, _) =>
        {
            int count = links.Text.Split(['\r', '\n'], StringSplitOptions.TrimEntries | StringSplitOptions.RemoveEmptyEntries)
                .Count(line => !line.StartsWith('#'));
            draftCount.Text = $"{count:N0} of 500 links" + (count > 500 ? " · Split this list before reviewing." : "");
        };
        form.Children.Add(Card(new StackPanel { Spacing = 10, Children =
        {
            Heading("Source and destination"), links,
            Bar(draftCount, ActionButton("Clear draft", async () =>
            {
                if (HasDraft && await ConfirmAsync("Clear this draft?",
                    "Discard these links, schedule, name and checksum. The folder, Browser page and queue stay unchanged.", "Clear draft"))
                    ResetDraft();
            })), folder,
            Bar(ActionButton("Choose folder…", async () =>
            {
                if (await OpenFolderAsync() is not string path) return;
                folder.Text = destination = await CheckFolderAsync(path);
            }), ActionButton("Use Downloads", async () =>
            {
                var path = (await CallAsync(new { op = "downloads_folder" })).GetString()
                    ?? throw new IOException("Choose a local download folder.");
                folder.Text = destination = path;
            }), ActionButton("Import lists…", ImportAsync)),
            Body("Suggestions are numbered if needed. A custom name must be free. Fetch never replaces or runs a download.")
        } }));
        form.Children.Add(Card(new StackPanel { Spacing = 10, Children =
        {
            Heading("Schedule and verify"), schedule,
            Bar(ScheduleButton("Now", 0), ScheduleButton("In 1 hour", 1), ScheduleButton("Tomorrow", 24)),
            Body("Keep Fetch open to start on time. Reopened queues wait for Resume queue."), name, checksum,
            Body("Check that you trust each source. The local queue and history contain full links, including private query strings.")
        } }));
        var pause = ActionButton("Pause queue", ToggleQueueAsync);
        QueueChanged += () => pause.Content = status?.Paused == true ? "Resume queue" : "Pause queue";
        intakeCommands.Children.Add(pause);
        intakeCommands.Children.Add(ActionButton("Review downloads", ReviewAsync, true));
        AddPage("Add links", "\uE710", intakePage, commands: intakeCommands);
        AddPage("History", "\uE81C", DownloadPage(history), RefreshQueueAsync, ActionButton("Clear history", ClearHistoryAsync));
        AddPage("Preferences", "\uE713", DownloadPage(Card(new StackPanel { Spacing = 8, Children =
        {
            Heading("Download location"), defaultFolder, ActionButton("Change default folder…", SaveLocationAsync),
            Body("New drafts use this local folder. Adding a batch remembers its destination. Existing transfers keep their original targets.")
        } }), Card(new StackPanel { Spacing = 12, Children =
        {
            Heading("Queue limits"), slots, retries, speed,
            Body("Speed limits apply when starting or resuming. Reducing the slot count does not interrupt existing downloads."),
            ActionButton("Save limits", SaveLimitsAsync, true)
        } }), Card(new StackPanel { Spacing = 8, Children =
        {
            Heading("Local storage"),
            Body("Only this preview uses its queue. Partial downloads and resume metadata stay beside the destination. Completed files are marked with the Windows Internet zone."),
            Body("Remove discards verified partial data. Forget only removes the queue entry and leaves partial data on disk. Clearing history forgets links, not completed files."),
            ActionButton("Open preview data folder", ShowQueueFolderAsync)
        } })));
        BuildBrowser();
    }

    private Button ScheduleButton(string text, int hours) => ActionButton(text, () =>
    {
        schedule.Text = hours == 0 ? "" : DateTime.Now.AddHours(hours).ToString("yyyy-MM-dd HH:mm", CultureInfo.InvariantCulture);
        return Task.CompletedTask;
    });

    private async Task SaveLimitsAsync()
    {
        if (new[] { slots.Value, retries.Value, speed.Value }.Any(n => !double.IsFinite(n) || Math.Truncate(n) != n))
            throw new InvalidOperationException("Use whole numbers for all three limits.");
        await ChangeAsync(new { op = "settings", slots = (int)slots.Value, attempts = (int)retries.Value, limit = (int)speed.Value });
        Notify("Saved queue limits.", InfoBarSeverity.Success);
    }

    private async Task<string> CheckFolderAsync(string path) =>
        (await CallAsync(new { op = "validate_folder", folder = path })).GetString()
            ?? throw new IOException("Choose an existing local folder.");

    private async Task SaveLocationAsync()
    {
        if (await OpenFolderAsync() is not string path) return;
        string remembered = await CheckFolderAsync(path);
        if (!await ConfirmAsync("Remember this download location?",
            $"{remembered}\n\nExisting transfers and drafts with a destination keep their current folder.", "Save default")) return;
        await ChangeAsync(new { op = "location", folder = remembered, confirmed = true });
        if (destination == null || (!HasDraft && !Reviewing)) folder.Text = destination = remembered;
        Notify("Saved the default folder.", InfoBarSeverity.Success);
    }

    private async Task ShowQueueFolderAsync()
    {
        string path = (await CallAsync(new { op = "data_folder" })).GetString() ?? throw new IOException("Queue folder unavailable.");
        if (!await Launcher.LaunchFolderAsync(await StorageFolder.GetFolderFromPathAsync(path)))
            throw new IOException("Couldn’t open the preview data folder.");
    }

    private async Task ToggleQueueAsync()
    {
        if (status == null) { Notify("Load the queue first."); return; }
        if (status.Paused)
        {
            if (await ConfirmAsync("Resume the queue?", "Due requests will connect to their source sites. Scheduled items will start when due while this window remains open.", "Resume queue"))
                await ChangeAsync(new { op = "resume_queue", confirmed = true });
        }
        else await ChangeAsync(new { op = "pause_queue" });
    }

    private async Task ClearHistoryAsync()
    {
        var ids = jobs.Where(j => j.State == "Complete").Select(j => j.Id).ToArray();
        if (ids.Length == 0) { Notify("No completed downloads to clear."); return; }
        if (await ConfirmAsync("Clear completed downloads?",
            $"Forget all {ids.Length} completed entries and source links, including hidden rows. Downloaded files are kept.", "Clear history"))
            await ChangeAsync(new { op = "clear", ids, confirmed = true });
    }

    private void ResetDraft() => links.Text = name.Text = checksum.Text = schedule.Text = "";

    private async Task ReviewAsync()
    {
        if (editing || importing || closing || Reviewing) return;
        if (string.IsNullOrEmpty(destination)) { Notify("Choose a download folder first."); return; }
        editing = true;
        editor.IsEnabled = false;
        try
        {
            var draft = new { op = "review", links = links.Text, name = name.Text, hash = checksum.Text, time = schedule.Text, folder = destination };
            var batch = (await CallAsync(draft)).Deserialize<Batch>(JsonSerializerOptions.Web)
                ?? throw new InvalidDataException("Could not review links.");
            var targets = new ListView { MaxHeight = 245, SelectionMode = ListViewSelectionMode.Single };
            var selected = Body("");
            selected.IsTextSelectionEnabled = true;
            AutomationProperties.SetName(targets, "Reviewed file names and source sites");
            targets.ItemsSource = batch.Names.Zip(batch.Origins, (item, site) => $"{item}   ·   {site}").ToArray();
            targets.SelectionChanged += (_, _) =>
            {
                int i = targets.SelectedIndex;
                if (i >= 0) selected.Text = $"{batch.Origins[i]}\n{System.IO.Path.Combine(batch.Folder, batch.Names[i])}";
            };
            targets.SelectedIndex = 0;
            string timing = $"Start: {batch.Start}" + (batch.Paused ? " · Queue paused; resume separately." : "");
            string safety = $"{batch.Origins.Distinct().Count()} source site(s)   ·   {batch.Insecure} unencrypted HTTP link(s)";
            editor.Content = Card(new StackPanel { Spacing = 10, Children =
            {
                Heading($"Review {batch.Count} download(s)"), Body($"{timing}\n{safety}"), targets, selected,
                Body(string.IsNullOrWhiteSpace(checksum.Text) ? "No publisher checksum supplied." : $"Expected SHA-256: {checksum.Text}"),
                Body("Names include any collision suffixes. No requests yet. Review expires after five minutes. Edit links to recheck the original addresses."),
                Bar(ActionButton("Add to queue…", () => CommitAsync(batch, timing, safety), true),
                    ActionButton("Edit links", async () =>
                    {
                        try { await ChangeAsync(new { op = "discard" }); }
                        finally { RestoreForm(); }
                    }))
            } });
            intakeCommands.Visibility = Visibility.Collapsed;
            intakePage?.ChangeView(null, 0, null);
        }
        finally { editor.IsEnabled = true; editing = false; }
    }

    private void RestoreForm()
    {
        editor.Content = form;
        intakeCommands.Visibility = Visibility.Visible;
        intakePage?.ChangeView(null, 0, null);
    }

    private async Task CommitAsync(Batch batch, string timing, string safety)
    {
        if (editing || closing || importing || !Reviewing) return;
        if (!await ConfirmAsync($"Queue {batch.Count} reviewed download(s)?",
            $"{batch.Folder}\n{timing}\n{safety}\n\nDownloads contact the listed sites and may follow redirects. Full URLs are stored locally. Existing files are never replaced.", "Add to queue")) return;
        editing = true;
        editor.IsEnabled = false;
        try
        {
            RenderQueue(await CallAsync(new { op = "add", token = batch.Token, confirmed = true }));
            ResetDraft();
            selectDownload?.Invoke(batch.Token);
            GoTo(0);
            Notify($"Added {batch.Count} download(s).", InfoBarSeverity.Success);
        }
        finally { RestoreForm(); editor.IsEnabled = true; editing = false; }
    }

    private async Task ChangeAsync(object request)
    {
        if (editing || closing || importing) throw new InvalidOperationException("Wait for the current queue change.");
        editing = true;
        try { RenderQueue(await CallAsync(request)); }
        finally { editing = false; }
    }

    private async Task RefreshQueueAsync()
    {
        if (polling || editing || closing) return;
        polling = true;
        try { RenderQueue(await CallAsync(new { op = "state", revision = status?.Revision })); }
        catch
        {
            queueTimer.Stop();
            queueUnavailable = true;
            totals.Text = "Queue unavailable";
            queueNote.Text = "Retry after checking the preview data folder and storage.";
            queueCommands.Children.Clear();
            queueCommands.Children.Add(ActionButton("Retry", RefreshQueueAsync));
            queueCommands.Children.Add(ActionButton("Open preview data folder", ShowQueueFolderAsync));
            throw;
        }
        finally { polling = false; }
    }

    private void RenderQueue(JsonElement reply)
    {
        var next = reply.Deserialize<QueueStatus>(JsonSerializerOptions.Web)
            ?? throw new InvalidDataException("No download queue returned.");
        bool changed = next.Revision != status?.Revision;
        if (status == null)
        {
            slots.Value = next.Slots;
            speed.Value = next.Limit;
            retries.Value = next.Attempts;
            if (destination == null && next.Folder.Length > 0) folder.Text = destination = next.Folder;
        }
        if (next.Jobs != null)
        {
            if (status != null) AnnounceTransitions(next.Jobs);
            jobs = next.Jobs;
        }
        status = next;
        defaultFolder.Text = next.Folder.Length == 0 ? "No default download folder selected." : next.Folder;
        int waiting = jobs.Count(j => j.State == "Ready" && !next.Active.Any(t => t.Id == j.Id));
        ulong rate = (ulong)next.Active.Sum(t => (double)t.Speed);
        totals.Text = $"{next.Active.Length} / {next.Slots} transferring   ·   {waiting} waiting   ·   {Bytes(rate)}/s";
        TrackRate(rate, next.Active.Length != 0);
        queueNote.Text = next.Paused
            ? "Queue paused. Resume to run approved, due downloads. Individually paused items stay paused."
            : $"{jobs.Count(j => j.State == "Paused")} paused   ·   {jobs.Count(j => j.State == "Failed")} failed   ·   {jobs.Count(j => j.State == "Complete")} completed";
        if (changed || queueUnavailable)
        {
            queueUnavailable = false;
            queueCommands.Children.Clear();
            queueCommands.Children.Add(ActionButton(next.Paused ? "Resume queue" : "Pause queue", ToggleQueueAsync));
            queueCommands.Children.Add(ActionButton("Refresh", RefreshQueueAsync));
        }
        QueueChanged?.Invoke();
        queueTimer.Stop();
        if (next.Active.Length > 0 || (!next.Paused && waiting > 0))
        {
            queueTimer.Interval = TimeSpan.FromMilliseconds(next.Active.Length > 0 ? 475 : 1000);
            queueTimer.Start();
        }
    }

    private async Task<bool> CloseDownloadsAsync()
    {
        if (editing || importing || closing || polling) return false;
        closing = true;
        try
        {
            bool underway = status?.Active.Length > 0 || (status?.Paused == false && jobs.Any(j => j.State == "Ready"));
            if ((underway || HasDraft || !string.IsNullOrWhiteSpace(browserLinks.Text) || UnsavedPreferences) && !await ConfirmAsync("Close Fetch?",
                "This discards unsaved edits and pauses pending transfers. Partial files are kept for resume. An in-flight request may take a moment to stop.",
                underway ? "Pause and close" : "Discard and close")) return false;
            if (underway) totals.Text = "Pausing downloads and saving progress…";
            await CallAsync(new { op = "shutdown" });
            queueTimer.Stop();
            return true;
        }
        catch
        {
            totals.Text = "Couldn’t save the queue. Check storage and retry.";
            throw;
        }
        finally { closing = false; }
    }

    partial void OnPreviewClosed() => queueTimer.Stop();
}
