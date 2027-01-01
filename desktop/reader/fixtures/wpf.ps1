# 試験用の WPF の画面。`-Many` を付けると、部品を 1 万個並べた画面になる。
param([int]$Many = 0, [string]$Title = 'TITLE-MARK - WPF', [string]$Report = '', [switch]$Slider, [string]$GrowWhen = '')
Add-Type -AssemblyName PresentationFramework
$xaml = @'
<Window xmlns="http://schemas.microsoft.com/winfx/2006/xaml/presentation"
        xmlns:x="http://schemas.microsoft.com/winfx/2006/xaml"
        Width="640" Height="560" Left="40" Top="40" ShowActivated="True">
  <DockPanel>
    <Menu DockPanel.Dock="Top">
      <MenuItem Header="File"><MenuItem Header="Open"/></MenuItem>
      <MenuItem Header="Edit" IsEnabled="False"/>
    </Menu>
    <StackPanel x:Name="Body" Margin="8">
      <Button x:Name="Save" Content="Save" Width="120" Height="30" HorizontalAlignment="Left"/>
      <Button x:Name="Locked" Content="Locked" IsEnabled="False"/>
      <CheckBox x:Name="Auto" Content="Auto save" IsChecked="True"/>
      <RadioButton Content="Fast" IsChecked="True"/>
      <TextBox x:Name="Who" AutomationProperties.Name="Your name" Text="VALUE-MARK"/>
      <PasswordBox x:Name="Secret" AutomationProperties.Name="Secret code"/>
      <ComboBox AutomationProperties.Name="Section" SelectedIndex="0"><ComboBoxItem Content="COMBO-MARK"/></ComboBox>
      <TextBlock Text="BODY-MARK"/>
      <TabControl Height="60"><TabItem Header="General"/><TabItem Header="Detail"/></TabControl>
      <ListBox><ListBoxItem Content="ITEM-MARK"/></ListBox>
      <ListView x:Name="Table" Height="70"><ListView.View><GridView>
        <GridViewColumn Header="COLUMN-MARK" DisplayMemberBinding="{Binding}"/></GridView></ListView.View></ListView>
    </StackPanel>
  </DockPanel>
</Window>
'@
$window = [Windows.Markup.XamlReader]::Parse($xaml)
$window.Title = $Title
$body = $window.FindName('Body')
$hidden = 'HIDDEN-MARK'
$window.FindName('Secret').Password = $hidden
$window.FindName('Table').Items.Add('CELL-MARK') | Out-Null
$window.FindName('Save').Add_Click({ $window.FindName('Auto').IsChecked = $false })
if ($Slider) {
  # 数値の値（RangeValue）だけを持ち、文字列の値を持たない部品。
  $knob = New-Object Windows.Controls.Slider
  $knob.Maximum = 100
  $knob.Value = 37.5
  [Windows.Automation.AutomationProperties]::SetName($knob, 'Volume')
  $body.Children.Insert(0, $knob)
}
$fill = {
  param([int]$count)
  $body.Children.Clear()
  $wrap = New-Object Windows.Controls.WrapPanel
  for ($i = 0; $i -lt $count; $i++) {
    $button = New-Object Windows.Controls.Button
    $button.Content = "b$i"; $button.Width = 6; $button.Height = 5; $button.FontSize = 2
    $wrap.Children.Add($button) | Out-Null
  }
  $body.Children.Add($wrap) | Out-Null
}
if ($GrowWhen) {
  # このファイルができたら、同じ窓のまま部品を 1 万個に増やし、題名を変えて知らせる。
  $waiting = New-Object Windows.Threading.DispatcherTimer
  $waiting.Interval = [TimeSpan]::FromMilliseconds(200)
  $waiting.Add_Tick({
    if (Test-Path $GrowWhen) { $waiting.Stop(); & $fill 10000; $window.Title = 'GROWN' }
  })
  $waiting.Start()
} elseif ($Many -gt 0) { & $fill $Many }
if ($Report) {
  $write = {
    if ($window.WindowState -eq 'Minimized') { return }
    $lines = foreach ($name in 'Save', 'Auto', 'Who', 'Secret') {
      $part = $window.FindName($name)
      $from = $part.PointToScreen((New-Object Windows.Point 0, 0))
      $to = $part.PointToScreen((New-Object Windows.Point $part.ActualWidth, $part.ActualHeight))
      "$name $($from.X) $($from.Y) $($to.X - $from.X) $($to.Y - $from.Y)"
    }
    Set-Content -Path $Report -Value $lines
  }
  $window.Add_ContentRendered($write)
  # 動かしたり大きさを変えたりした後の位置に書き直す。
  $timer = New-Object Windows.Threading.DispatcherTimer
  $timer.Interval = [TimeSpan]::FromSeconds(1)
  $timer.Add_Tick($write)
  $timer.Start()
}
$window.ShowDialog() | Out-Null
