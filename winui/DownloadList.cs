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
    private readonly Grid graph = new() { Height = 78, ColumnSpacing = 2 };
    private readonly TextBlock peak = Hint("");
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
                var bar = new Rectangle
                {
                    Fill = accent, VerticalAlignment = VerticalAlignment.Bottom, Height = 0,
                    RadiusX = 1.5, RadiusY = 1.5, Stretch = Stretch.Fill
                };
                Grid.SetColumn(bar, i);
                graph.Children.Add(bar);
            }
            graph.ActualThemeChanged += (_, _) =>
            {
                var brush = (Brush)Application.Current.Resources["PreviewAccent"];
                foreach (Rectangle bar in graph.Children) bar.Fill = brush;
            };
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
            string reading = $"{entry.At:T}   ·   {Bytes(entry.Rate)}/s";
            ToolTipService.SetToolTip(bar, reading);
            AutomationProperties.SetName(bar, reading);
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
            SelectedIndex = 0, HorizontalAlignment = HorizontalAlignment.Stretch
        };
        var table = new DownloadTable();
        table.Configure("File · source", completed ? "Completed" : "Status", completed ? "Size" : "Bytes · rate");
        var list = table.Rows;
        list.MaxHeight = completed ? 524 : 390;
        AutomationProperties.SetName(list, completed ? "Completed downloads" : "Queued and active downloads");
        AutomationProperties.SetName(query, completed ? "Search download history" : "Search downloads");
        AutomationProperties.SetName(category, "Download status");
        var empty = completed
            ? RustyUi.Empty("\uE81C", "No completed downloads", "Completed files, checksums and finish times will appear here.")
            : RustyUi.Empty("\uE896", "No pending downloads", "Add links (Ctrl+N) or drop web links, .txt lists or .url shortcuts here for review.");
        var noMatch = RustyUi.Empty("\uE721", "No matches", "Clear the filters to see all items.");
        var count = Hint("");
        var title = TitleText("");
        var detail = Body("");
        var source = Hint("");
        var path = Body("");
        var hash = Body("");
        var progress = new ProgressBar { Maximum = 1 };
        var amount = RustyUi.Cell("", true);
        amount.TextWrapping = TextWrapping.Wrap;
        amount.TextTrimming = TextTrimming.None;
        var rate = RustyUi.Cell("", true);
        var remaining = RustyUi.Cell("", true);
        var readings = Stack(progress,
            RustyUi.Cells((Caption("Transferred"), 1), (amount, 1.7)),
            RustyUi.Cells((Caption("Speed"), 1), (rate, 1.7)),
            RustyUi.Cells((Caption("Time left"), 1), (remaining, 1.7)));
        var actions = RustyUi.Toolbar();
        actions.Visibility = ShowIf(!completed);
        var removal = RustyUi.Toolbar();
        var tools = RustyUi.Toolbar();
        source.IsTextSelectionEnabled = path.IsTextSelectionEnabled = hash.IsTextSelectionEnabled = true;
        AutomationProperties.SetName(progress, "Selected file download progress");
        var section = Card(Stack(title, source, detail, readings, actions,
            RustyUi.Inset(Stack(Caption("Destination"), path, hash)), tools, removal));
        section.VerticalAlignment = VerticalAlignment.Top;
        var files = Card(table);
        files.VerticalAlignment = VerticalAlignment.Top;
        var workspace = RustyUi.Pair(files, section, 816, 1.4);
        empty.Visibility = noMatch.Visibility = workspace.Visibility = Visibility.Collapsed;
        FrameworkElement filters = completed ? query : RustyUi.Pair(query, category, 430, 2.45);
        panel.Children.Add(Card(RustyUi.Pair(filters, count, completed ? 740 : 690, completed ? .8 : 2.4)));
        panel.Children.Add(empty);
        panel.Children.Add(noMatch);
        panel.Children.Add(workspace);
        Job[] rows = [];
        var activeIds = new HashSet<ulong>();
        long nextStart = long.MaxValue;
        (ulong Id, string State, bool Active, bool Scheduled, bool Stopping)? shown = null;
        long now = 0;
        bool changing = false;

        Transfer? Active(Job row) => status?.Active.FirstOrDefault(t => t.Id == row.Id);
        bool Scheduled(Job row) => row.State == "Ready" && row.Start > now;
        static string Finished(Job row) => row.At.HasValue ? LocalTime(row.At.Value) : "Unknown time";
        string Description(Job row) => completed
            ? $"{Bytes(row.Bytes)}   ·   {Finished(row)}"
            : Active(row)?.Phase ?? (Scheduled(row)
                ? $"{(row.Retries > 0 ? $"Retry {row.Retries}" : "Scheduled")}   ·   {LocalTime(row.Start)}"
                : row.State == "Ready" ? "Queued" : row.State);

        DownloadLine Line(Job row)
        {
            if (completed) return new(row.Id, row.Name, row.Source, Finished(row), Bytes(row.Bytes), row.Verified ? "Matched" : "");
            var active = Active(row);
            return new(row.Id, row.Name, row.Source, Description(row),
                active == null ? "—" : Bytes(active.Bytes), active == null ? "" : $"{Bytes(active.Speed)}/s");
        }

        void Select()
        {
            if (changing) return;
            var row = rows.ElementAtOrDefault(list.SelectedIndex);
            section.Visibility = ShowIf(row != null);
            if (row == null) return;
            var transfer = Active(row);
            title.Text = row.Name;
            detail.Text = Description(row);
            source.Text = row.Source;
            path.Text = row.Path;
            hash.Text = $"{(completed ? "SHA-256" : "Expected SHA-256")}\n{row.Hash}";
            hash.Visibility = ShowIf(!string.IsNullOrEmpty(row.Hash));
            if (row.Error != null) detail.Text += $"   ·   {row.Error}";
            if (row.Verified) detail.Text += "   ·   Matched the supplied SHA-256";
            if (row.Retries > 0 && !Scheduled(row)) detail.Text += $"   ·   {row.Retries} retries";
            readings.Visibility = ShowIf(transfer != null);
            if (transfer != null)
            {
                amount.Text = Bytes(transfer.Bytes);
                progress.IsIndeterminate = transfer.Total is not > 0;
                if (transfer.Total is ulong total && total > 0)
                {
                    progress.Value = Math.Min(1, (double)transfer.Bytes / total);
                    amount.Text += $" of {Bytes(total)} ({progress.Value:P0})";
                }
                rate.Text = $"{Bytes(transfer.Speed)}/s";
                remaining.Text = transfer.Speed > 0 && transfer.Total is ulong size && size > transfer.Bytes
                    ? $"{(size - transfer.Bytes) / transfer.Speed} s" : "—";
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
                else actions.Children.Add(Hint("Waiting for the current request to stop…"));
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
            removal.Children.Add(Change("Remove", "remove", completed
                ? "Forget this history entry and its link. The downloaded file is kept."
                : "Forget this transfer and delete its unfinished partial data."));
        }

        void Display()
        {
            now = DateTimeOffset.Now.ToUnixTimeSeconds();
            activeIds.Clear();
            if (!completed && status != null)
            {
                activeIds.UnionWith(status.Active.Select(t => t.Id));
                nextStart = jobs.Where(Scheduled).Select(row => row.Start).DefaultIfEmpty(long.MaxValue).Min();
            }
            var previous = rows.ElementAtOrDefault(list.SelectedIndex)?.Id;
            string filter = query.Text.Trim();
            var found = jobs.Where(row => (row.State == "Complete") == completed &&
                (row.Name.Contains(filter, StringComparison.OrdinalIgnoreCase) ||
                 row.Source.Contains(filter, StringComparison.OrdinalIgnoreCase)) &&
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
            changing = true;
            try
            {
                int selected = rows.Length == 0 ? -1 : Math.Max(0, Array.FindIndex(rows, row => row.Id == previous));
                table.Show(rows.Select(Line).ToArray(), selected);
            }
            finally { changing = false; }
            bool filtered = category.SelectedIndex > 0 || filter.Length > 0;
            workspace.Visibility = ShowIf(rows.Length > 0);
            noMatch.Visibility = ShowIf(rows.Length == 0 && filtered);
            empty.Visibility = ShowIf(rows.Length == 0 && !filtered);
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
        QueueChanged += () =>
        {
            if (status == null) return;
            long clock = DateTimeOffset.Now.ToUnixTimeSeconds();
            if (status.Jobs != null || (!completed && (clock < now || clock >= nextStart ||
                !activeIds.SetEquals(status.Active.Select(t => t.Id)))))
            {
                Display();
                return;
            }
            if (completed) return;
            // Between revisions the engine sends progress only for active transfers.
            int selected = list.SelectedIndex;
            changing = true;
            try
            {
                foreach (var transfer in status.Active)
                {
                    int index = Array.FindIndex(rows, row => row.Id == transfer.Id);
                    if (index >= 0) table.Update(index, Line(rows[index]));
                }
                if (list.SelectedIndex != selected) list.SelectedIndex = selected;
            }
            finally { changing = false; }
            Select();
        };
    }
}
