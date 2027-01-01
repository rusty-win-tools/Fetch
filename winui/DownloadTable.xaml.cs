using System.Collections.ObjectModel;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;

namespace RustyPreview;

internal sealed record DownloadLine(ulong Id, string Name, string Origin, string State, string Amount, string Rate = "")
{
    public override string ToString() => string.Join(" · ", new[] { Name, Origin, State, Amount, Rate }.Where(s => !string.IsNullOrEmpty(s)));
}

public sealed partial class DownloadTable : UserControl
{
    private ObservableCollection<DownloadLine> lines = [];
    private double amountWidth = 1;
    internal ListView Rows => Files;

    public DownloadTable() => InitializeComponent();

    internal void Configure(string name, string state, string amount, double amountWeight = 1)
    {
        amountWidth = amountWeight;
        Headings.Child = Columns(RustyUi.Cell(name, muted: true), RustyUi.Cell(state, muted: true),
            RustyUi.Cell(amount, true, true));
    }

    private Grid Columns(FrameworkElement file, FrameworkElement state, FrameworkElement amount) =>
        RustyUi.Cells((file, 1.9), (state, 1.3), (amount, amountWidth));

    private void BindLine(FrameworkElement sender, DataContextChangedEventArgs args)
    {
        if (sender is not Border host || args.NewValue is not DownloadLine line) return;
        static StackPanel Pair(string primary, string secondary, bool numeric = false)
        {
            var panel = new StackPanel { Spacing = 2, VerticalAlignment = VerticalAlignment.Center };
            panel.Children.Add(RustyUi.Cell(primary, numeric));
            if (!string.IsNullOrEmpty(secondary)) panel.Children.Add(RustyUi.Cell(secondary, numeric, true));
            return panel;
        }
        var state = RustyUi.Cell(line.State);
        state.TextWrapping = TextWrapping.Wrap;
        state.MaxLines = 2;
        host.Child = Columns(Pair(line.Name, line.Origin), state, Pair(line.Amount, line.Rate, true));
        string summary = line.ToString();
        AutomationProperties.SetName(host, summary);
        ToolTipService.SetToolTip(host, summary);
    }

    internal void Show(DownloadLine[] next, int selection)
    {
        // Replace only changing readings while the queue order is stable.
        if (next.Length != lines.Count || !next.Select(row => row.Id).SequenceEqual(lines.Select(row => row.Id)))
        {
            lines = new ObservableCollection<DownloadLine>(next);
            Files.ItemsSource = lines;
        }
        else
        {
            for (int i = 0; i < next.Length; i++) Update(i, next[i]);
        }
        if (Files.SelectedIndex != selection) Files.SelectedIndex = selection;
    }

    internal void Update(int index, DownloadLine line)
    {
        if (lines[index] != line) lines[index] = line;
    }
}
