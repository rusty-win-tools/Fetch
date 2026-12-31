using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Media;
using Microsoft.UI.Xaml.Shapes;
using Windows.ApplicationModel.DataTransfer;
using Windows.Storage;
using Windows.System;

namespace RustyPreview;

public sealed partial class MainWindow
{
    private readonly StackPanel transferChart = new() { Spacing = 6, Visibility = Visibility.Collapsed };
    private readonly Queue<(DateTime At, ulong Rate)> samples = [];
    private readonly Grid graph = new() { Height = 60, ColumnSpacing = 1 };
    private readonly TextBlock peak = Caption("");
    private DateTime lastSample;

    private void TrackRate(ulong rate, bool active)
    {
        var now = DateTime.Now;
        if (!active && (samples.Count == 0 || samples.Last().Rate == 0)) return;
        if (active && (now - lastSample).TotalMilliseconds is >= 0 and < 850) return;
        lastSample = now;
        const int capacity = 60;
        if (samples.Count == 0)
        {
            var accent = (Brush)Application.Current.Resources["PreviewAccent"];
            for (int i = 0; i < capacity; i++)
            {
                graph.ColumnDefinitions.Add(new ColumnDefinition());
                var bar = new Rectangle { Fill = accent, VerticalAlignment = VerticalAlignment.Bottom, Height = 0 };
                Grid.SetColumn(bar, i);
                graph.Children.Add(bar);
            }
            transferChart.Children.Add(graph);
            transferChart.Children.Add(peak);
            transferChart.Visibility = Visibility.Visible;
        }
        samples.Enqueue((now, rate));
        if (samples.Count > capacity) samples.Dequeue();
        ulong max = samples.Max(entry => entry.Rate);
        int index = 0;
        foreach (var entry in samples)
        {
            var bar = (Rectangle)graph.Children[index++];
            bar.Height = entry.Rate == 0 ? 1 : Math.Max(2, (double)entry.Rate / max * graph.Height);
            ToolTipService.SetToolTip(bar, $"{entry.At:T}   ·   {Bytes(entry.Rate)}/s");
        }
        peak.Text = $"Recent transfer rates   ·   {samples.Count} samples   ·   Peak {Bytes(max)}/s   ·   Last {now:T}";
        AutomationProperties.SetName(graph, peak.Text);
    }

    private void AnnounceTransitions(Job[] next)
    {
        var previous = jobs.ToDictionary(job => job.Id);
        int saved = 0, failed = 0, retries = 0;
        foreach (var job in next)
        {
            if (!previous.TryGetValue(job.Id, out var old)) continue;
            if (job.State == "Complete" && old.State != job.State) saved++;
            if (job.State == "Failed" && old.State != job.State) failed++;
            if (job.State == "Ready" && job.Retries > old.Retries) retries++;
        }
        if (saved + failed + retries > 0)
            Notify($"Transfers updated: {saved} saved, {failed} failed, {retries} scheduled for retry.",
                failed > 0 ? InfoBarSeverity.Warning : saved > 0 ? InfoBarSeverity.Success : InfoBarSeverity.Informational);
    }

    private static string LocalTime(long value) => value is >= -62135596800 and <= 253402300799
        ? DateTimeOffset.FromUnixTimeSeconds(value).ToLocalTime().ToString("g") : "Unknown time";

    private async Task RevealDownloadAsync(Job job)
    {
        var target = await CallAsync(new { op = "reveal", id = job.Id });
        string parent = target.GetProperty("folder").GetString() ?? throw new IOException("No download folder.");
        var folder = await StorageFolder.GetFolderFromPathAsync(parent);
        var options = new FolderLauncherOptions();
        if (target.GetProperty("file").GetString() is string name && await folder.TryGetItemAsync(name) is StorageFile file)
            options.ItemsToSelect.Add(file);
        if (!await Launcher.LaunchFolderAsync(folder, options)) throw new IOException("Couldn’t show the download folder.");
        if (job.State == "Complete" && options.ItemsToSelect.Count == 0)
            Notify("The original file wasn’t available to select. Opened its folder instead.");
    }

    private async Task CopyDownloadAsync(Job job, bool link)
    {
        string text = job.Hash;
        if (link)
        {
            if (!await ConfirmAsync("Copy the full download address?",
                $"{job.Name} from {job.Source}\n\nOther apps can read the clipboard. The link includes any private query string. Windows clipboard history and roaming will be disabled for this copy.", "Copy link")) return;
            text = (await CallAsync(new { op = "copy_link", id = job.Id, confirmed = true })).GetString()
                ?? throw new InvalidDataException("The download link is no longer available.");
        }
        var data = new DataPackage();
        data.SetText(text);
        if (!Clipboard.SetContentWithOptions(data, new ClipboardContentOptions { IsAllowedInHistory = false, IsRoamable = false }))
            throw new IOException("Couldn’t copy to the Windows clipboard. Try again.");
        Notify(link ? "Copied the download link." : "Copied the SHA-256 checksum.", InfoBarSeverity.Success);
    }

    private void BuildList(StackPanel panel, bool completed)
    {
        var query = new TextBox { PlaceholderText = "Filter by file name or source", IsSpellCheckEnabled = false };
        var category = new ComboBox
        {
            ItemsSource = new[] { "All transfers", "Active", "Scheduled", "Paused", "Failed" },
            SelectedIndex = 0, Visibility = ShowIf(!completed)
        };
        var list = new ListView { SelectionMode = ListViewSelectionMode.Single, MaxHeight = 240 };
        AutomationProperties.SetName(list, completed ? "Completed downloads" : "Queued and active downloads");
        AutomationProperties.SetName(query, completed ? "Search download history" : "Search downloads");
        AutomationProperties.SetName(category, "Download status");
        var empty = Body(completed ? "No completed downloads yet." : "Choose Add links to queue a download.");
        var count = Caption("");
        var inspector = new StackPanel { Spacing = 8 };
        var section = Card(inspector);
        section.Visibility = Visibility.Collapsed;
        panel.Children.Add(Card(new StackPanel { Spacing = 8, Children =
        {
            Row(new FontIcon { Glyph = "\uE721", FontSize = 16 }, query, category), count, empty, list
        } }));
        panel.Children.Add(section);
        var title = Heading("");
        var detail = Body("");
        var path = Body("");
        var hash = Body("");
        var progress = new ProgressBar { Maximum = 1 };
        var actions = Bar();
        var removal = Bar();
        var tools = Bar();
        path.IsTextSelectionEnabled = hash.IsTextSelectionEnabled = true;
        AutomationProperties.SetName(progress, "Selected file download progress");
        inspector.Children.Add(title);
        inspector.Children.Add(detail);
        inspector.Children.Add(progress);
        inspector.Children.Add(path);
        inspector.Children.Add(hash);
        inspector.Children.Add(tools);
        inspector.Children.Add(actions);
        inspector.Children.Add(removal);
        Job[] rows = [];
        string[] labels = [];
        (ulong Id, string State, bool Active, bool Scheduled, bool Stopping)? shown = null;
        long now = 0;
        bool changing = false;

        Transfer? Active(Job row) => status?.Active.FirstOrDefault(t => t.Id == row.Id);
        bool Scheduled(Job row) => row.State == "Ready" && row.Start > now;
        string Description(Job row) => completed
            ? $"{Bytes(row.Bytes)}   ·   {LocalTime(row.At ?? 0)}"
            : Active(row)?.Phase ?? (Scheduled(row)
                ? $"{(row.Retries > 0 ? $"Retry {row.Retries}" : "Scheduled")}   ·   {LocalTime(row.Start)}"
                : row.State == "Ready" ? "Queued" : row.State);

        void Select()
        {
            if (changing) return;
            var row = rows.ElementAtOrDefault(list.SelectedIndex);
            section.Visibility = ShowIf(row != null);
            if (row == null) return;
            var transfer = Active(row);
            title.Text = row.Name;
            detail.Text = Description(row);
            path.Text = $"{row.Source}\n{row.Path}";
            hash.Text = $"{(completed ? "SHA-256" : "Expected SHA-256")}   {row.Hash}";
            hash.Visibility = ShowIf(!string.IsNullOrEmpty(row.Hash));
            if (row.Error != null) detail.Text += $"   ·   {row.Error}";
            if (row.Verified) detail.Text += "   ·   Matched the supplied SHA-256";
            if (row.Retries > 0 && !Scheduled(row)) detail.Text += $"   ·   {row.Retries} retries";
            progress.Visibility = ShowIf(transfer != null);
            if (transfer != null)
            {
                string amount = Bytes(transfer.Bytes);
                progress.IsIndeterminate = transfer.Total is not > 0;
                if (transfer.Total is ulong total && total > 0)
                {
                    progress.Value = Math.Min(1, (double)transfer.Bytes / total);
                    amount += $" of {Bytes(total)} ({progress.Value:P0})";
                }
                detail.Text += $"   ·   {amount}   ·   {Bytes(transfer.Speed)}/s";
                if (transfer.Speed > 0 && transfer.Total is ulong size && size > transfer.Bytes)
                    detail.Text += $"   ·   {(size - transfer.Bytes) / transfer.Speed} s left";
            }
            var identity = (row.Id, row.State, transfer != null, Scheduled(row), transfer?.Phase == "Pausing");
            if (shown == identity) return;
            shown = identity;
            actions.Children.Clear();
            removal.Children.Clear();
            tools.Children.Clear();
            tools.Children.Add(ActionButton("Show in folder", () => RevealDownloadAsync(row)));
            tools.Children.Add(ActionButton("Copy link…", () => CopyDownloadAsync(row, true)));
            if (!string.IsNullOrEmpty(row.Hash))
                tools.Children.Add(ActionButton("Copy SHA-256", () => CopyDownloadAsync(row, false)));
            Button Change(string text, string op, string? warning = null, bool accent = false) => ActionButton(text, async () =>
            {
                if (warning != null && !await ConfirmAsync($"{text} {row.Name}?", warning, text)) return;
                await ChangeAsync(new { op, id = row.Id, confirmed = warning != null });
            }, accent);
            if (transfer != null)
            {
                if (transfer.Phase != "Pausing") actions.Children.Add(Change("Pause", "pause"));
                else actions.Children.Add(Caption("Waiting for the current request to stop…"));
                return;
            }
            if (!completed)
            {
                if (row.State == "Ready" && !Scheduled(row)) actions.Children.Add(Change("Pause", "pause"));
                else actions.Children.Add(Change(Scheduled(row) ? "Start now" : "Resume", "resume",
                    $"Queue this file from {row.Source}. An incompatible server response may require a full download. A paused queue stays paused.", true));
                actions.Children.Add(Change("Move to front", "front"));
                actions.Children.Add(Change("Restart", "restart",
                    "Discard this transfer’s saved partial file, then queue it from byte zero. Existing completed files are not replaced."));
                removal.Children.Add(Change("Forget only", "forget",
                    "Stop tracking this transfer and forget its link. Any unfinished file and resume metadata stay on disk and cannot be resumed from the queue."));
            }
            (completed ? actions : removal).Children.Add(Change("Remove", "remove", completed
                ? "Forget this history entry and its link. The downloaded file is kept."
                : "Forget this transfer and delete its unfinished partial data."));
        }

        void Display()
        {
            now = DateTimeOffset.Now.ToUnixTimeSeconds();
            var previous = rows.ElementAtOrDefault(list.SelectedIndex)?.Id;
            var found = jobs.Where(row => (row.State == "Complete") == completed &&
                (row.Name.Contains(query.Text.Trim(), StringComparison.OrdinalIgnoreCase) ||
                 row.Source.Contains(query.Text.Trim(), StringComparison.OrdinalIgnoreCase)) &&
                (category.SelectedIndex switch
                {
                    1 => Active(row) != null,
                    2 => Scheduled(row),
                    3 => row.State == "Paused",
                    4 => row.State == "Failed",
                    _ => true
                }));
            rows = (completed ? found.OrderByDescending(row => row.At) : found).ToArray();
            count.Text = completed
                ? $"{rows.Length} completed   ·   {Bytes((ulong)rows.Sum(row => (double)row.Bytes))}   ·   {rows.Count(row => row.Verified)} matched a publisher checksum"
                : $"{rows.Length} transfers shown";
            var text = rows.Select(row => $"{row.Name}   ·   {Description(row)}   ·   {row.Source}").ToArray();
            if (!text.SequenceEqual(labels))
            {
                changing = true;
                labels = text;
                list.ItemsSource = labels;
                list.SelectedIndex = rows.Length == 0 ? -1 : Math.Max(0, Array.FindIndex(rows, row => row.Id == previous));
                changing = false;
            }
            empty.Visibility = ShowIf(rows.Length == 0);
            empty.Text = category.SelectedIndex > 0 || query.Text.Length > 0 ? "No matches. Clear the filters to see all items."
                : completed ? "Completed files, checksums and finish times will appear here." : "Choose Add links to queue a download.";
            Select();
        }

        list.SelectionChanged += (_, _) => Select();
        query.TextChanged += (_, _) => Display();
        category.SelectionChanged += (_, _) => Display();
        if (!completed) selectDownload = id =>
        {
            query.Text = "";
            category.SelectedIndex = 0;
            int index = Array.FindIndex(rows, job => job.Id == id);
            if (index < 0) return;
            list.SelectedIndex = index;
            list.ScrollIntoView(list.SelectedItem);
        };
        QueueChanged += Display;
    }
}
