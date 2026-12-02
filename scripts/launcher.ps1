# A window to set this fork up, build it and start the title, without typing commands
# (README.md, "The launcher (UM-Launcher)").
#   UM-Launcher.cmd (a double click)   or   powershell -ExecutionPolicy Bypass -STA -File scripts\launcher.ps1
# Windows PowerShell 5.1 and WPF, both part of Windows 10 and 11: the launcher itself is not
# built or installed. It writes two files in this folder, both git-ignored: victory.toml (your
# folders) and launcher.json (your choices). The title is started by scripts\play.ps1 in a console
# window of its own; the window shows the command line it will run, so a run can be told to others.
# -Shot <folder>   draws the three pages into PNG files there and ends; it writes nothing else.
# (This file is ASCII only: Windows PowerShell reads a script without a byte order mark as ANSI.)
param([string]$Shot = '')
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName PresentationFramework, PresentationCore, WindowsBase, System.Windows.Forms

$root = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
$tomlPath = Join-Path $root 'victory.toml'
$statePath = Join-Path $root 'launcher.json'
$utf8 = New-Object System.Text.UTF8Encoding($false)
$tick = [string][char]0x2713
$cross = [string][char]0x2717

$xaml = @'
<Window xmlns="http://schemas.microsoft.com/winfx/2006/xaml/presentation"
        xmlns:x="http://schemas.microsoft.com/winfx/2006/xaml"
        Title="UM-Launcher" Width="1000" Height="760" MinWidth="900" MinHeight="620"
        Background="#141A2C" Foreground="#E4E9F5" FontFamily="Segoe UI" FontSize="13"
        UseLayoutRounding="True" WindowStartupLocation="CenterScreen">
  <Window.Resources>
    <SolidColorBrush x:Key="Ink" Color="#E4E9F5"/>
    <SolidColorBrush x:Key="Deep" Color="#2B3FBF"/>
    <LinearGradientBrush x:Key="Band" StartPoint="0,0" EndPoint="1,0">
      <GradientStop Color="#2B3FBF" Offset="0"/><GradientStop Color="#1379C4" Offset="0.55"/><GradientStop Color="#0FA79B" Offset="1"/>
    </LinearGradientBrush>
    <SolidColorBrush x:Key="Muted" Color="#9AA7C2"/>
    <SolidColorBrush x:Key="Line" Color="#313C5C"/>
    <SolidColorBrush x:Key="Surface" Color="#1D253D"/>
    <SolidColorBrush x:Key="Accent" Color="#35C4B5"/>
    <SolidColorBrush x:Key="Bad" Color="#FF8078"/>
    <SolidColorBrush x:Key="Warn" Color="#F0B560"/>
    <Style x:Key="Card" TargetType="Border">
      <Setter Property="Background" Value="{StaticResource Surface}"/>
      <Setter Property="BorderBrush" Value="{StaticResource Line}"/>
      <Setter Property="BorderThickness" Value="1"/>
      <Setter Property="CornerRadius" Value="8"/>
      <Setter Property="Padding" Value="18,14,18,16"/>
      <Setter Property="Margin" Value="0,0,0,12"/>
    </Style>
    <Style x:Key="H" TargetType="TextBlock">
      <Setter Property="FontSize" Value="15"/>
      <Setter Property="FontWeight" Value="SemiBold"/>
      <Setter Property="Foreground" Value="#A9B8FF"/>
      <Setter Property="Margin" Value="0,0,0,4"/>
    </Style>
    <Style x:Key="Hint" TargetType="TextBlock">
      <Setter Property="Foreground" Value="{StaticResource Muted}"/>
      <Setter Property="TextWrapping" Value="Wrap"/>
      <Setter Property="FontSize" Value="12"/>
    </Style>
    <Style x:Key="Label" TargetType="TextBlock">
      <Setter Property="FontWeight" Value="SemiBold"/>
      <Setter Property="Margin" Value="0,12,0,6"/>
    </Style>
    <Style TargetType="ScrollBar">
      <Setter Property="Width" Value="10"/>
      <Setter Property="Background" Value="Transparent"/>
      <Setter Property="Template">
        <Setter.Value>
          <ControlTemplate TargetType="ScrollBar">
            <Grid Background="Transparent">
              <Track x:Name="PART_Track" IsDirectionReversed="True">
                <Track.Thumb>
                  <Thumb>
                    <Thumb.Template>
                      <ControlTemplate TargetType="Thumb"><Border Background="#3D4A6E" CornerRadius="3" Margin="2,0"/></ControlTemplate>
                    </Thumb.Template>
                  </Thumb>
                </Track.Thumb>
              </Track>
            </Grid>
          </ControlTemplate>
        </Setter.Value>
      </Setter>
    </Style>
    <Style TargetType="TextBox">
      <Setter Property="Background" Value="#10162A"/>
      <Setter Property="Foreground" Value="{StaticResource Ink}"/>
      <Setter Property="CaretBrush" Value="{StaticResource Ink}"/>
      <Setter Property="SelectionBrush" Value="#4C63E0"/>
      <Setter Property="Padding" Value="6,5"/>
      <Setter Property="BorderBrush" Value="{StaticResource Line}"/>
      <Setter Property="VerticalContentAlignment" Value="Center"/>
    </Style>
    <Style TargetType="CheckBox">
      <Setter Property="Foreground" Value="{StaticResource Ink}"/>
      <Setter Property="Margin" Value="0,5,0,0"/>
      <Setter Property="VerticalContentAlignment" Value="Center"/>
    </Style>
    <Style x:Key="Btn" TargetType="Button">
      <Setter Property="Background" Value="{StaticResource Surface}"/>
      <Setter Property="Foreground" Value="{StaticResource Ink}"/>
      <Setter Property="BorderBrush" Value="{StaticResource Line}"/>
      <Setter Property="Padding" Value="14,6"/>
      <Setter Property="Margin" Value="8,0,0,0"/>
      <Setter Property="Cursor" Value="Hand"/>
      <Setter Property="Template">
        <Setter.Value>
          <ControlTemplate TargetType="Button">
            <Border x:Name="b" Background="{TemplateBinding Background}" BorderBrush="{TemplateBinding BorderBrush}"
                    BorderThickness="1" CornerRadius="6" Padding="{TemplateBinding Padding}">
              <ContentPresenter HorizontalAlignment="Center" VerticalAlignment="Center"/>
            </Border>
            <ControlTemplate.Triggers>
              <Trigger Property="IsMouseOver" Value="True"><Setter TargetName="b" Property="Opacity" Value="0.82"/></Trigger>
              <Trigger Property="IsKeyboardFocused" Value="True"><Setter TargetName="b" Property="BorderBrush" Value="{StaticResource Deep}"/></Trigger>
              <Trigger Property="IsEnabled" Value="False"><Setter Property="Opacity" Value="0.4"/></Trigger>
            </ControlTemplate.Triggers>
          </ControlTemplate>
        </Setter.Value>
      </Setter>
    </Style>
    <Style x:Key="Go" TargetType="Button" BasedOn="{StaticResource Btn}">
      <Setter Property="Background" Value="{StaticResource Band}"/>
      <Setter Property="BorderBrush" Value="{StaticResource Deep}"/>
      <Setter Property="Foreground" Value="White"/>
      <Setter Property="FontWeight" Value="SemiBold"/>
    </Style>
    <Style x:Key="Chip" TargetType="RadioButton">
      <Setter Property="Margin" Value="0,0,6,0"/>
      <Setter Property="Cursor" Value="Hand"/>
      <Setter Property="Template">
        <Setter.Value>
          <ControlTemplate TargetType="RadioButton">
            <Border x:Name="b" Background="{StaticResource Surface}" BorderBrush="{StaticResource Line}"
                    BorderThickness="1" CornerRadius="15" Padding="14,5">
              <ContentPresenter x:Name="c" TextElement.Foreground="{StaticResource Ink}"/>
            </Border>
            <ControlTemplate.Triggers>
              <Trigger Property="IsMouseOver" Value="True"><Setter TargetName="b" Property="BorderBrush" Value="{StaticResource Muted}"/></Trigger>
              <Trigger Property="IsKeyboardFocused" Value="True"><Setter TargetName="b" Property="BorderBrush" Value="{StaticResource Accent}"/></Trigger>
              <Trigger Property="IsChecked" Value="True">
                <Setter TargetName="b" Property="Background" Value="{StaticResource Deep}"/>
                <Setter TargetName="b" Property="BorderBrush" Value="{StaticResource Deep}"/>
                <Setter TargetName="c" Property="TextElement.Foreground" Value="White"/>
              </Trigger>
              <Trigger Property="IsEnabled" Value="False"><Setter Property="Opacity" Value="0.4"/></Trigger>
            </ControlTemplate.Triggers>
          </ControlTemplate>
        </Setter.Value>
      </Setter>
    </Style>
    <Style x:Key="Step" TargetType="RadioButton">
      <Setter Property="Foreground" Value="{StaticResource Ink}"/>
      <Setter Property="Cursor" Value="Hand"/>
      <Setter Property="Margin" Value="0,0,34,0"/>
      <Setter Property="Template">
        <Setter.Value>
          <ControlTemplate TargetType="RadioButton">
            <Border x:Name="b" Background="Transparent" BorderBrush="Transparent" BorderThickness="0,0,0,3" Padding="0,10,6,10">
              <ContentPresenter/>
            </Border>
            <ControlTemplate.Triggers>
              <Trigger Property="IsKeyboardFocused" Value="True"><Setter TargetName="b" Property="BorderBrush" Value="{StaticResource Line}"/></Trigger>
              <Trigger Property="IsChecked" Value="True"><Setter TargetName="b" Property="BorderBrush" Value="{StaticResource Accent}"/></Trigger>
            </ControlTemplate.Triggers>
          </ControlTemplate>
        </Setter.Value>
      </Setter>
    </Style>
  </Window.Resources>

  <Grid x:Name="Root" Background="#141A2C">
    <Grid.RowDefinitions>
      <RowDefinition Height="Auto"/><RowDefinition Height="Auto"/><RowDefinition Height="Auto"/><RowDefinition Height="*"/>
    </Grid.RowDefinitions>

    <Border Background="{StaticResource Band}" Padding="28,16,28,16"><Grid>
      <StackPanel Orientation="Horizontal" VerticalAlignment="Center">
        <TextBlock Text="UM-Launcher" FontSize="26" FontWeight="Bold" Foreground="White"/>
        <TextBlock Text="VIctory on AMD Radeon" FontSize="14" Foreground="#D9E8FF" Margin="12,0,0,4" VerticalAlignment="Bottom"/>
      </StackPanel>
      <StackPanel Orientation="Horizontal" HorizontalAlignment="Right" VerticalAlignment="Bottom">
        <TextBlock x:Name="CommitText" Foreground="#D9E8FF" FontSize="12" VerticalAlignment="Center"/>
        <Button x:Name="ReadmeBtn" Style="{StaticResource Btn}" Content="README" Padding="10,3" Margin="12,0,0,0"/>
        <Button x:Name="ShortcutBtn" Style="{StaticResource Btn}" Content="Desktop shortcut" Padding="10,3"/>
      </StackPanel>
    </Grid></Border>

    <Border Grid.Row="1" BorderBrush="{StaticResource Line}" BorderThickness="0,0,0,1" Margin="28,6,28,0">
      <StackPanel Orientation="Horizontal">
        <RadioButton x:Name="Step1" Style="{StaticResource Step}" IsChecked="True">
          <StackPanel Orientation="Horizontal">
            <Border x:Name="Step1Dot" Width="28" Height="28" CornerRadius="14" Background="{StaticResource Line}" Margin="0,0,10,0">
              <TextBlock x:Name="Step1Num" Text="1" FontWeight="SemiBold" HorizontalAlignment="Center" VerticalAlignment="Center"/>
            </Border>
            <StackPanel>
              <TextBlock Text="Your game" FontWeight="SemiBold" FontSize="14"/>
              <TextBlock x:Name="Step1Note" Foreground="{StaticResource Muted}" FontSize="12"/>
            </StackPanel>
          </StackPanel>
        </RadioButton>
        <RadioButton x:Name="Step2" Style="{StaticResource Step}">
          <StackPanel Orientation="Horizontal">
            <Border x:Name="Step2Dot" Width="28" Height="28" CornerRadius="14" Background="{StaticResource Line}" Margin="0,0,10,0">
              <TextBlock x:Name="Step2Num" Text="2" FontWeight="SemiBold" HorizontalAlignment="Center" VerticalAlignment="Center"/>
            </Border>
            <StackPanel>
              <TextBlock Text="Build" FontWeight="SemiBold" FontSize="14"/>
              <TextBlock x:Name="Step2Note" Foreground="{StaticResource Muted}" FontSize="12"/>
            </StackPanel>
          </StackPanel>
        </RadioButton>
        <RadioButton x:Name="Step3" Style="{StaticResource Step}">
          <StackPanel Orientation="Horizontal">
            <Border x:Name="Step3Dot" Width="28" Height="28" CornerRadius="14" Background="{StaticResource Line}" Margin="0,0,10,0">
              <TextBlock x:Name="Step3Num" Text="3" FontWeight="SemiBold" HorizontalAlignment="Center" VerticalAlignment="Center"/>
            </Border>
            <StackPanel>
              <TextBlock Text="Play" FontWeight="SemiBold" FontSize="14"/>
              <TextBlock x:Name="Step3Note" Foreground="{StaticResource Muted}" FontSize="12"/>
            </StackPanel>
          </StackPanel>
        </RadioButton>
      </StackPanel>
    </Border>

    <TextBlock x:Name="AdminNote" Grid.Row="2" Margin="28,10,28,0" Foreground="{StaticResource Warn}" TextWrapping="Wrap" Visibility="Collapsed"
               Text="This window runs as administrator. Close it and start it the normal way: as administrator the driver keeps its shader cache elsewhere, and every start compiles again."/>

    <!-- 1: your game -->
    <ScrollViewer x:Name="Page1" Grid.Row="3" VerticalScrollBarVisibility="Auto" Padding="28,16,28,8">
      <StackPanel>
        <Border Style="{StaticResource Card}">
          <StackPanel>
            <TextBlock Style="{StaticResource H}" Text="The title's executable"/>
            <TextBlock Style="{StaticResource Hint}" Text="Your own copy of the title: the .exe in the folder that holds the whole package (its archives and libraries beside it). Keep that folder outside this one."/>
            <Grid Margin="0,10,0,0">
              <Grid.ColumnDefinitions><ColumnDefinition Width="*"/><ColumnDefinition Width="Auto"/></Grid.ColumnDefinitions>
              <TextBox x:Name="ExeBox"/>
              <Button x:Name="ExeBrowse" Grid.Column="1" Style="{StaticResource Btn}" Content="Browse..."/>
            </Grid>
            <StackPanel x:Name="ExeChecks" Margin="0,8,0,0"/>
          </StackPanel>
        </Border>
        <Border Style="{StaticResource Card}">
          <StackPanel>
            <TextBlock Style="{StaticResource H}" Text="FSR 4 and frame generation (optional)"/>
            <TextBlock Style="{StaticResource Hint}" Text="A folder, outside this one, with AMD's two libraries from the FSR SDK 2.4.0. Only for upscaling and frame generation; the README says how to check the files."/>
            <Grid Margin="0,10,0,0">
              <Grid.ColumnDefinitions><ColumnDefinition Width="*"/><ColumnDefinition Width="Auto"/><ColumnDefinition Width="Auto"/></Grid.ColumnDefinitions>
              <TextBox x:Name="FfxBox"/>
              <Button x:Name="FfxBrowse" Grid.Column="1" Style="{StaticResource Btn}" Content="Browse..."/>
              <Button x:Name="FfxWeb" Grid.Column="2" Style="{StaticResource Btn}" Content="AMD's download page"/>
            </Grid>
            <StackPanel x:Name="FfxChecks" Margin="0,8,0,0"/>
          </StackPanel>
        </Border>
        <Border Style="{StaticResource Card}">
          <StackPanel>
            <TextBlock Style="{StaticResource H}" Text="Where things are kept (optional)"/>
            <TextBlock Style="{StaticResource Hint}" Text="Left empty, both are under %LOCALAPPDATA%\victory. The cache grows to several GB; another drive is fine."/>
            <Grid Margin="0,10,0,0">
              <Grid.ColumnDefinitions><ColumnDefinition Width="110"/><ColumnDefinition Width="*"/><ColumnDefinition Width="Auto"/></Grid.ColumnDefinitions>
              <Grid.RowDefinitions><RowDefinition/><RowDefinition/></Grid.RowDefinitions>
              <TextBlock Text="Cache" VerticalAlignment="Center"/>
              <TextBox x:Name="CacheBox" Grid.Column="1"/>
              <Button x:Name="CacheBrowse" Grid.Column="2" Style="{StaticResource Btn}" Content="Browse..."/>
              <TextBlock Grid.Row="1" Text="Saved games" VerticalAlignment="Center" Margin="0,8,0,0"/>
              <TextBox x:Name="DataBox" Grid.Row="1" Grid.Column="1" Margin="0,8,0,0"/>
              <Button x:Name="DataBrowse" Grid.Row="1" Grid.Column="2" Style="{StaticResource Btn}" Content="Browse..." Margin="8,8,0,0"/>
            </Grid>
          </StackPanel>
        </Border>
        <DockPanel>
          <Button x:Name="ToBuild" DockPanel.Dock="Right" Style="{StaticResource Go}" Content="Next: build"/>
          <TextBlock x:Name="PathsNote" Style="{StaticResource Hint}" VerticalAlignment="Center"/>
        </DockPanel>
      </StackPanel>
    </ScrollViewer>

    <!-- 2: build -->
    <Grid x:Name="Page2" Grid.Row="3" Margin="28,16,28,18" Visibility="Collapsed">
      <Grid.RowDefinitions><RowDefinition Height="Auto"/><RowDefinition Height="*"/></Grid.RowDefinitions>
      <Grid>
        <Grid.ColumnDefinitions><ColumnDefinition Width="*"/><ColumnDefinition Width="12"/><ColumnDefinition Width="*"/></Grid.ColumnDefinitions>
        <Border Style="{StaticResource Card}">
          <StackPanel>
            <TextBlock Style="{StaticResource H}" Text="What a build needs"/>
            <StackPanel x:Name="NeedChecks" Margin="0,4,0,0"/>
            <WrapPanel Margin="-8,12,0,0">
              <Button x:Name="GetRust" Style="{StaticResource Btn}" Content="Install Rust" Visibility="Collapsed"/>
              <Button x:Name="GetMsvc" Style="{StaticResource Btn}" Content="Install the C++ build tools" Visibility="Collapsed"/>
              <Button x:Name="NeedAgain" Style="{StaticResource Btn}" Content="Check again"/>
            </WrapPanel>
            <TextBlock x:Name="NeedNote" Style="{StaticResource Hint}" Margin="0,8,0,0"/>
          </StackPanel>
        </Border>
        <Border Grid.Column="2" Style="{StaticResource Card}">
          <StackPanel>
            <TextBlock Style="{StaticResource H}" Text="Build victory.exe"/>
            <StackPanel x:Name="BuildKind" Orientation="Horizontal" Margin="0,6,0,0">
              <RadioButton Style="{StaticResource Chip}" Tag="diag" Content="Diagnostics" IsChecked="True"/>
              <RadioButton Style="{StaticResource Chip}" Tag="release" Content="Release"/>
            </StackPanel>
            <TextBlock x:Name="BuildNote" Style="{StaticResource Hint}" Margin="0,8,0,0"/>
            <StackPanel x:Name="BuildChecks" Margin="0,8,0,0"/>
            <WrapPanel Margin="-8,12,0,0">
              <Button x:Name="BuildBtn" Style="{StaticResource Go}" Content="Build"/>
              <Button x:Name="StopBtn" Style="{StaticResource Btn}" Content="Stop" IsEnabled="False"/>
              <Button x:Name="PullBtn" Style="{StaticResource Btn}" Content="Get the newest source" Visibility="Collapsed"/>
            </WrapPanel>
          </StackPanel>
        </Border>
      </Grid>
      <Border Grid.Row="1" Background="#0B0F1C" CornerRadius="8" Padding="4">
        <Grid>
          <Grid.RowDefinitions><RowDefinition Height="Auto"/><RowDefinition Height="*"/></Grid.RowDefinitions>
          <DockPanel Margin="10,6,10,4">
            <ProgressBar x:Name="TaskBar" DockPanel.Dock="Right" Width="120" Height="4" IsIndeterminate="False" Visibility="Hidden"
                         Foreground="#35D0C0" Background="#2A3557" BorderThickness="0"/>
            <TextBlock x:Name="TaskNote" Foreground="#9FB0D0" FontSize="12" Text="Nothing is running. What a build writes shows here."/>
          </DockPanel>
          <TextBox x:Name="TaskOut" Grid.Row="1" IsReadOnly="True" Background="#0B0F1C" Foreground="#D6E2F5" BorderThickness="0"
                   FontFamily="Cascadia Mono, Consolas" FontSize="12" VerticalScrollBarVisibility="Auto" HorizontalScrollBarVisibility="Disabled"
                   VerticalContentAlignment="Top" TextWrapping="Wrap" Padding="6,0"/>
        </Grid>
      </Border>
    </Grid>

    <!-- 3: play -->
    <Grid x:Name="Page3" Grid.Row="3" Margin="28,16,28,18" Visibility="Collapsed">
      <Grid.ColumnDefinitions><ColumnDefinition Width="*"/><ColumnDefinition Width="14"/><ColumnDefinition Width="310"/></Grid.ColumnDefinitions>
      <ScrollViewer VerticalScrollBarVisibility="Auto">
        <StackPanel Margin="0,0,6,0">
          <Border Style="{StaticResource Card}">
            <StackPanel>
              <TextBlock Style="{StaticResource H}" Text="Settings"/>
              <StackPanel x:Name="Preset" Orientation="Horizontal" Margin="0,6,0,0">
                <RadioButton Style="{StaticResource Chip}" Tag="standard" Content="Standard" IsChecked="True"/>
                <RadioButton Style="{StaticResource Chip}" Tag="fast" Content="Fast"/>
                <RadioButton Style="{StaticResource Chip}" Tag="safe" Content="Safe"/>
              </StackPanel>
              <TextBlock x:Name="PresetNote" Style="{StaticResource Hint}" Margin="0,8,0,0"/>
              <CheckBox x:Name="RtBox" Margin="0,12,0,0" Content="Ray-traced indirect light: lit interiors, about a third slower"/>
              <TextBlock Style="{StaticResource Label}" Text="Console"/>
              <StackPanel x:Name="ConsoleKind" Orientation="Horizontal">
                <RadioButton Style="{StaticResource Chip}" Tag="x" Content="Series X" IsChecked="True"/>
                <RadioButton Style="{StaticResource Chip}" Tag="s" Content="Series S"/>
              </StackPanel>
              <TextBlock Style="{StaticResource Hint}" Margin="0,6,0,0" Text="Series S: a 1080p output and less memory asked for, for cards short of memory. Not with FSR or frame generation."/>
            </StackPanel>
          </Border>
          <Border Style="{StaticResource Card}">
            <StackPanel>
              <TextBlock Style="{StaticResource H}" Text="Upscaling"/>
              <StackPanel x:Name="Fsr" Orientation="Horizontal" Margin="0,6,0,0">
                <RadioButton Style="{StaticResource Chip}" Tag="off" Content="Off" IsChecked="True"/>
                <RadioButton Style="{StaticResource Chip}" Tag="native" Content="Native"/>
                <RadioButton Style="{StaticResource Chip}" Tag="ultra" Content="Ultra"/>
                <RadioButton Style="{StaticResource Chip}" Tag="quality" Content="Quality"/>
                <RadioButton Style="{StaticResource Chip}" Tag="balanced" Content="Balanced"/>
                <RadioButton Style="{StaticResource Chip}" Tag="performance" Content="Performance"/>
              </StackPanel>
              <TextBlock Style="{StaticResource Hint}" Margin="0,8,0,0" Text="AMD's FSR 4 on your card, to 3840x2160. It needs the FidelityFX folder of step 1."/>
              <CheckBox x:Name="FgBox" Margin="0,10,0,0" Content="Frame generation (with FSR, Quality if none is chosen; the real frames get slower)"/>
            </StackPanel>
          </Border>
          <Border Style="{StaticResource Card}">
            <StackPanel>
              <TextBlock Style="{StaticResource H}" Text="The start"/>
              <TextBlock Style="{StaticResource Label}" Text="Build to run" Margin="0,4,0,6"/>
              <StackPanel x:Name="RunBuild" Orientation="Horizontal">
                <RadioButton Style="{StaticResource Chip}" Tag="diag" Content="Diagnostics" IsChecked="True"/>
                <RadioButton Style="{StaticResource Chip}" Tag="release" Content="Release"/>
              </StackPanel>
              <CheckBox x:Name="WarmBox" Margin="0,12,0,0" Content="Warm up first: shaders translated and known pipelines made before the title starts"/>
              <CheckBox x:Name="RecordBox" Content="Write this run's pipelines down, for the warm-ups after it"/>
              <DockPanel Margin="0,5,0,0">
                <Button x:Name="LogsBtn" DockPanel.Dock="Right" Style="{StaticResource Btn}" Content="Open the logs" Padding="10,3"/>
                <CheckBox x:Name="LogBox" Margin="0" Content="Keep a log of this run (target\logs)"/>
              </DockPanel>
            </StackPanel>
          </Border>
          <Border Style="{StaticResource Card}">
            <StackPanel>
              <TextBlock Style="{StaticResource H}" Text="More"/>
              <CheckBox x:Name="PanelBox" Content="The run's numbers on the picture (F3 shows and hides them)"/>
              <CheckBox x:Name="KbmBox" Content="Keyboard and mouse as the pad (W A S D; F2 locks the mouse, Esc frees it)"/>
              <CheckBox x:Name="BorderlessBox" Content="A window without a frame, fitted to the screen"/>
              <CheckBox x:Name="Menus60Box" Content="Let the title go above 30 fps (menus and videos reach 60)"/>
              <TextBlock Style="{StaticResource Label}" Text="Other switches"/>
              <TextBox x:Name="MoreBox" AcceptsReturn="True" Height="70" VerticalContentAlignment="Top" VerticalScrollBarVisibility="Auto"
                       FontFamily="Cascadia Mono, Consolas" FontSize="12"/>
              <TextBlock Style="{StaticResource Hint}" Margin="0,6,0,0" Text="One a line, as NAME=value, from the README's table of switches. For example VICTORY_OUTPUT=2560x1440"/>
            </StackPanel>
          </Border>
        </StackPanel>
      </ScrollViewer>
      <Border Grid.Column="2" Style="{StaticResource Card}" Margin="0" VerticalAlignment="Top">
        <StackPanel>
          <TextBlock Style="{StaticResource H}" Text="This run"/>
          <StackPanel x:Name="RunChecks" Margin="0,4,0,0"/>
          <Button x:Name="PlayBtn" Style="{StaticResource Go}" Content="Play" FontSize="18" Padding="14,12" Margin="0,14,0,0"/>
          <Button x:Name="WarmBtn" Style="{StaticResource Btn}" Content="Warm up only" Margin="0,8,0,0"/>
          <Button x:Name="AllBtn" Style="{StaticResource Btn}" Content="Prebuild everything (about an hour, once)" Margin="0,8,0,0"/>
          <TextBlock Foreground="{StaticResource Muted}" FontSize="12" TextWrapping="Wrap" Margin="0,6,0,0"
                     Text="Without it the game runs all the same, but the first time something new is drawn on this PC (a gun's first shot, an explosion, a new place) the picture can stand still for up to a second while it is built; after that it is remembered. Prebuilding builds all of it now, without starting the game: about an hour on an 8-core PC with nothing else running, longer on fewer cores. It says how far it is; you can close it and it goes on where it was the next time. Do it once, and again after a new graphics driver or a new build. It needs one earlier start into the world with &quot;Write this run's pipelines down&quot; ticked."/>
          <TextBlock Style="{StaticResource Label}" Text="As a command"/>
          <TextBox x:Name="CmdBox" IsReadOnly="True" TextWrapping="Wrap" FontFamily="Cascadia Mono, Consolas" FontSize="11"
                   MaxHeight="150" VerticalScrollBarVisibility="Auto" VerticalContentAlignment="Top"/>
          <Button x:Name="CopyBtn" Style="{StaticResource Btn}" Content="Copy" Margin="0,8,0,0" HorizontalAlignment="Left" Padding="10,3"/>
          <TextBlock Style="{StaticResource Hint}" Margin="0,10,0,0" Text="The title runs in a console window of its own; close the title by its own window. Do not build while it runs."/>
        </StackPanel>
      </Border>
    </Grid>
  </Grid>
</Window>
'@

# ---------- your choices and your folders ----------
$state = @{
    exe = ''; preset = 'standard'; rt = $false; console = 'x'; fsr = 'off'; framegen = $false; build = ''
    warm = $true; record = $false; log = $false; panel = $false; kbm = $false; borderless = $false; menus60 = $false; more = ''
}
if (Test-Path -LiteralPath $statePath) {
    try {
        $saved = Get-Content -Raw -LiteralPath $statePath | ConvertFrom-Json
        foreach ($k in @($state.Keys)) { if ($saved.PSObject.Properties[$k]) { $state[$k] = $saved.$k } }
    } catch { }
}
function Save-State {
    if ($Shot -or $script:loading) { return }
    [IO.File]::WriteAllText($statePath, ($state | ConvertTo-Json), $utf8)
}

# The four paths of victory.toml's [paths], read and written by line: everything else in the
# file (comments, test_titles) stays as it is.
function Read-Toml {
    $found = @{}
    if (-not (Test-Path -LiteralPath $tomlPath)) { return $found }
    foreach ($line in [IO.File]::ReadAllLines($tomlPath)) {
        if ($line -match "^\s*(\w+)\s*=\s*'([^']*)'") { $found[$Matches[1]] = $Matches[2] }
        elseif ($line -match '^\s*(\w+)\s*=\s*"([^"]*)"') { $found[$Matches[1]] = $Matches[2].Replace('\\', '\') }
    }
    return $found
}
function Set-TomlValue($lines, [string]$key, [string]$value) {
    $live = -1; $dead = -1; $paths = -1
    for ($i = 0; $i -lt $lines.Count; $i++) {
        if ($live -lt 0 -and $lines[$i] -match "^\s*$key\s*=") { $live = $i }
        if ($dead -lt 0 -and $lines[$i] -match "^\s*#\s*$key\s*=") { $dead = $i }
        if ($paths -lt 0 -and $lines[$i] -match '^\s*\[paths\]') { $paths = $i }
    }
    if ($value) {
        $new = "$key = '$value'"
        if ($live -ge 0) { $lines[$live] = $new }
        elseif ($dead -ge 0) { $lines[$dead] = $new }
        elseif ($paths -ge 0) { $lines.Insert($paths + 1, $new) }
        else { $lines.Add('[paths]'); $lines.Add($new) }
    } elseif ($live -ge 0) { $lines[$live] = '# ' + $lines[$live].TrimStart() }
}
function Test-Outside([string]$path) {
    try { $full = [IO.Path]::GetFullPath($path).TrimEnd('\') } catch { return $false }
    return -not ($full -eq $root -or $full.StartsWith($root + '\', [StringComparison]::OrdinalIgnoreCase))
}
# Writes victory.toml from the four boxes; returns what is wrong with them (nothing: written).
function Save-Paths {
    if ($Shot -or $script:loading) { return @() }
    $exe = $ui.ExeBox.Text.Trim().Trim('"')
    $values = [ordered]@{
        game_dir = $(if ($exe) { Split-Path $exe } else { '' })
        fidelityfx_dir = $ui.FfxBox.Text.Trim().Trim('"'); cache_dir = $ui.CacheBox.Text.Trim().Trim('"'); data_dir = $ui.DataBox.Text.Trim().Trim('"')
    }
    $wrong = @()
    foreach ($k in $values.Keys) {
        if (-not $values[$k]) { continue }
        if ($values[$k].Contains("'")) { $wrong += "$($values[$k]): a path with an apostrophe cannot be written to victory.toml." }
        elseif (-not (Test-Outside $values[$k])) { $wrong += "$($values[$k]) is inside this folder. The tools refuse that: keep it outside." }
    }
    if ($wrong) { return $wrong }
    $have = Test-Path -LiteralPath $tomlPath
    if (-not $have -and -not ($values.Values | Where-Object { $_ })) { return @() }
    $from = if ($have) { $tomlPath } else { Join-Path $root 'victory.example.toml' }
    $lines = New-Object 'System.Collections.Generic.List[string]'
    if (Test-Path -LiteralPath $from) { foreach ($l in [IO.File]::ReadAllLines($from)) { $lines.Add($l) } }
    $before = $lines -join "`n"
    foreach ($k in $values.Keys) {
        # (A game_dir already there stays when no executable is named yet.)
        if ($k -eq 'game_dir' -and -not $values[$k] -and $have) { continue }
        Set-TomlValue $lines $k $values[$k]
    }
    if (($lines -join "`n") -ne $before -or -not $have) { [IO.File]::WriteAllText($tomlPath, ($lines -join "`r`n") + "`r`n", $utf8) }
    return @()
}

# ---------- what is there ----------
function Find-Tool([string]$name) {
    $known = Get-Command "$name.exe" -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
    if ($known) { return $known.Source }
    # (Just installed: this window's PATH is from before.)
    $fresh = Join-Path $env:USERPROFILE ".cargo\bin\$name.exe"
    if (Test-Path -LiteralPath $fresh) { return $fresh }
    return $null
}
function Find-Msvc {
    $vswhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio\Installer\vswhere.exe'
    if (-not (Test-Path -LiteralPath $vswhere)) { return $null }
    return (& $vswhere -latest -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath 2>$null | Select-Object -First 1)
}
function Get-Victory([string]$kind) { Join-Path $root "target\$kind\victory.exe" }
function Test-Built([string]$kind) { Test-Path -LiteralPath (Get-Victory $kind) }
function Test-Running { [bool](Get-Process -Name victory -ErrorAction SilentlyContinue) }
function Get-Ffx {
    if ($env:VICTORY_FIDELITYFX_DIR) { return $env:VICTORY_FIDELITYFX_DIR }
    return $ui.FfxBox.Text.Trim().Trim('"')
}
# What is known of the executable named: a list of @{ ok; text } and whether a run can start.
function Get-ExeChecks {
    $exe = $ui.ExeBox.Text.Trim().Trim('"')
    $list = @(); $good = $false
    if (-not $exe) { $list += @{ ok = $null; text = 'Not named yet.' } }
    elseif (-not (Test-Path -LiteralPath $exe -PathType Leaf)) { $list += @{ ok = $false; text = 'There is no such file.' } }
    elseif (-not (Test-Outside $exe)) { $list += @{ ok = $false; text = 'It is inside this folder. Keep the title outside it.' } }
    else {
        $dir = Split-Path $exe
        $config = Test-Path -LiteralPath (Join-Path $dir 'MicrosoftGame.config')
        $archives = @(Get-ChildItem -LiteralPath $dir -File -Filter '*.rpf' -ErrorAction SilentlyContinue)
        $shaders = @($archives | Where-Object { $_.Name -like 'shaders*' })
        $list += @{ ok = $config; text = $(if ($config) { 'MicrosoftGame.config is beside it.' } else { 'No MicrosoftGame.config beside it: this is not the whole package, and the title stops in its first second.' }) }
        $list += @{ ok = [bool]$archives; text = $(if ($archives) { "$($archives.Count) archives beside it, $([math]::Round((($archives | Measure-Object Length -Sum).Sum) / 1GB)) GB." } else { 'None of the title''s archives are beside it: the whole package must be in this folder.' }) }
        if ($archives) { $list += @{ ok = $(if ($shaders) { $true } else { $null }); text = $(if ($shaders) { 'The shader archive is there, for the warm-up.' } else { 'No archive named shaders*: the warm-up reads the whole folder instead.' }) } }
        $good = $config -and [bool]$archives
    }
    return @{ list = $list; good = $good }
}
function Get-FfxChecks {
    $dir = $ui.FfxBox.Text.Trim().Trim('"')
    if (-not $dir) { return @(@{ ok = $null; text = 'Not named: upscaling and frame generation stay off.' }) }
    if (-not (Test-Path -LiteralPath $dir -PathType Container)) { return @(@{ ok = $false; text = 'There is no such folder.' }) }
    $list = @()
    foreach ($pair in @(@('amd_fidelityfx_upscaler_dx12.dll', 'upscaling and frame generation'), @('amd_fidelityfx_framegeneration_dx12.dll', 'frame generation'))) {
        $there = Test-Path -LiteralPath (Join-Path $dir $pair[0])
        $list += @{ ok = $there; text = $(if ($there) { "$($pair[0]) is there." } else { "No $($pair[0]) there (for $($pair[1]))." }) }
    }
    return $list
}
function Show-Checks($panel, $list) {
    $panel.Children.Clear()
    foreach ($item in $list) {
        $line = New-Object System.Windows.Controls.TextBlock
        $line.TextWrapping = 'Wrap'; $line.Margin = '0,2,0,0'
        if ($item.ok -eq $true) { $line.Text = "$tick  $($item.text)"; $line.Foreground = $window.Resources['Accent'] }
        elseif ($item.ok -eq $false) { $line.Text = "$cross  $($item.text)"; $line.Foreground = $window.Resources['Bad'] }
        elseif ($item.ok -eq 'warn') { $line.Text = "!  $($item.text)"; $line.Foreground = $window.Resources['Warn'] }
        else { $line.Text = "-  $($item.text)"; $line.Foreground = $window.Resources['Muted'] }
        [void]$panel.Children.Add($line)
    }
}
function Get-Chip($panel) { foreach ($c in $panel.Children) { if ($c.IsChecked) { return [string]$c.Tag } }; return '' }
function Set-Chip($panel, [string]$value) { foreach ($c in $panel.Children) { $c.IsChecked = ([string]$c.Tag -eq $value) } }
function Set-Step([int]$n, [bool]$done, [string]$note) {
    $ui["Step${n}Dot"].Background = $window.Resources[$(if ($done) { 'Accent' } else { 'Line' })]
    $ui["Step${n}Num"].Text = $(if ($done) { $tick } else { "$n" })
    $ui["Step${n}Num"].Foreground = $(if ($done) { [Windows.Media.Brushes]::Black } else { $window.Resources['Ink'] })
    $ui["Step${n}Note"].Text = $note
}

# ---------- the command a run is ----------
function Quote([string]$s) { "'" + $s.Replace("'", "''") + "'" }
function Get-More {
    $pairs = [ordered]@{}; $bad = @()
    if ($state.panel) { $pairs['VICTORY_PANEL'] = '1' }
    if ($state.kbm) { $pairs['VICTORY_KBM_PC'] = '1' }
    if ($state.borderless) { $pairs['VICTORY_BORDERLESS'] = '1' }
    if ($state.menus60) { $pairs['VICTORY_FRAME_INTERVAL_MS'] = '16.667' }
    foreach ($line in ([string]$state.more -split "`r?`n")) {
        $t = $line.Trim()
        if (-not $t) { continue }
        if ($t -match '^(VICTORY_[A-Z0-9_]+)\s*=\s*(.*)$') { $pairs[$Matches[1]] = $Matches[2].Trim().Trim('"').Trim("'") } else { $bad += $t }
    }
    return @{ pairs = $pairs; bad = $bad }
}
function Get-PlayCommand([switch]$WarmOnly, [switch]$All, [string]$LogName = '<time>') {
    $p = @('scripts\play.ps1', '-Exe', (Quote $state.exe))
    if ($state.preset -eq 'fast') { $p += '-Fast' } elseif ($state.preset -eq 'safe') { $p += '-Safe' }
    if ($state.rt) { $p += '-RayTracing' }
    if ($state.console -eq 's') { $p += '-SeriesS' }
    if ($state.fsr -ne 'off') { $p += '-Fsr4K', $state.fsr }
    if ($state.framegen) { $p += '-FrameGen' }
    if ($state.build -eq 'release') { $p += '-Build', 'release' }
    if ($state.record) { $p += '-Record' }
    if ($WarmOnly) { $p += '-WarmOnly'; if ($All) { $p += '-WarmAll' } } elseif (-not $state.warm) { $p += '-NoWarm' }
    $more = (Get-More).pairs
    if ($more.Count) { $p += '-More', ('@{' + (($more.Keys | ForEach-Object { "$_=$(Quote $more[$_])" }) -join '; ') + '}') }
    $line = $p -join ' '
    if ($state.log -and -not $WarmOnly) { $line += " *>&1 | Tee-Object " + (Quote "target\logs\run-$LogName.log") }
    return $line
}
function Get-RunChecks {
    $list = @(); $stop = $false
    $exe = Get-ExeChecks
    if (-not $exe.good) { $list += @{ ok = $false; text = 'The title''s executable is not set up (step 1).' }; $stop = $true }
    if (-not $state.build -or -not (Test-Built $state.build)) { $list += @{ ok = $false; text = 'victory.exe is not built yet (step 2).' }; $stop = $true }
    $upscaled = $state.fsr -ne 'off' -or $state.framegen
    if ($state.console -eq 's' -and $upscaled) { $list += @{ ok = $false; text = 'Series S does not go with FSR or frame generation.' }; $stop = $true }
    elseif ($upscaled) {
        $ffx = Get-Ffx
        $missing = @('amd_fidelityfx_upscaler_dx12.dll') + $(if ($state.framegen) { 'amd_fidelityfx_framegeneration_dx12.dll' } else { @() }) |
            Where-Object { -not $ffx -or -not (Test-Path -LiteralPath (Join-Path $ffx $_)) }
        if ($missing) { $list += @{ ok = $false; text = "FSR needs $($missing -join ' and ') in the FidelityFX folder (step 1)." }; $stop = $true }
    }
    $more = Get-More
    foreach ($b in $more.bad) { $list += @{ ok = $false; text = "Not a switch: $b (write NAME=value, the name beginning with VICTORY_)." }; $stop = $true }
    if (Test-Running) { $list += @{ ok = 'warn'; text = 'A victory.exe is running now.' }; $stop = $true }
    if (-not $stop) {
        $words = @($(switch ($state.preset) { 'fast' { 'the fast settings' } 'safe' { 'the safe settings' } default { 'the standard settings' } }))
        $words += $(if ($state.console -eq 's') { 'Series S' } else { 'Series X' })
        if ($state.rt) { $words += 'ray tracing' }
        if ($state.framegen) { $words += "frame generation over FSR $(if ($state.fsr -ne 'off') { $state.fsr } else { 'quality' })" }
        elseif ($state.fsr -ne 'off') { $words += "FSR $($state.fsr)" }
        $list += @{ ok = $true; text = "Ready: $($words -join ', '), the $(if ($state.build -eq 'release') { 'release' } else { 'diagnostics' }) build." }
        if ($state.build -eq 'release' -and ($more.pairs.Count -or $state.log)) { $list += @{ ok = 'warn'; text = 'The release build has few of the switches and no memory lines; for those and for logs to send, run the diagnostics build.' } }
        if ($state.warm -and -not $state.record) { $list += @{ ok = $null; text = 'The first warm-up of a build takes minutes; later ones a second.' } }
        if ($state.preset -eq 'fast') { $list += @{ ok = 'warn'; text = 'Fast: a tester saw stale reflections and trailing textures with these.' } }
    }
    return @{ list = $list; stop = $stop }
}

# ---------- showing it ----------
$presetNotes = @{
    standard = 'What this fork is played with: the settings that held for a tester over twenty hours and more.'
    fast = 'Eleven newer settings on top, about 5 to 7 ms a frame less. Not the default: a tester saw stale reflections and trailing textures with them.'
    safe = 'Without the newer, faster ways. The first thing to try when something is wrong.'
}
$buildNotes = @{
    diag = 'With every switch, the memory lines and the frame''s split in its log: the build this fork is measured with, and the one to send logs of.'
    release = 'For playing: about 4 % more frames a second standing still (one pair of runs). It has few of the switches and no memory lines.'
}
function Update-Paths {
    $exe = Get-ExeChecks
    Show-Checks $ui.ExeChecks $exe.list
    Show-Checks $ui.FfxChecks (Get-FfxChecks)
    Set-Step 1 $exe.good $(if ($exe.good) { 'found' } elseif ($ui.ExeBox.Text.Trim()) { 'something is missing' } else { 'name its executable' })
}
function Update-Build {
    $cargo = Find-Tool 'cargo'; $msvc = Find-Msvc
    $busy = [bool]$script:task; $running = Test-Running
    Show-Checks $ui.NeedChecks @(
        @{ ok = [bool]$cargo; text = $(if ($cargo) { "Rust: $cargo" } else { 'Rust (cargo) is not installed.' }) }
        # (Found by Visual Studio's own vswhere. An install it does not know is not ruled out,
        # so this one does not keep the Build button off: without the tools the build ends at linking.)
        @{ ok = $(if ($msvc) { $true } else { 'warn' }); text = $(if ($msvc) { "The C++ build tools: $msvc" } else { 'Visual Studio''s C++ build tools (MSVC x64) were not found. Without them a build ends at its last step.' }) }
    )
    $ui.GetRust.Visibility = $(if ($cargo) { 'Collapsed' } else { 'Visible' })
    $ui.GetMsvc.Visibility = $(if ($msvc) { 'Collapsed' } else { 'Visible' })
    $ui.NeedNote.Text = $(if ($cargo -and $msvc) { 'The first build fetches the pinned Rust toolchain and the crates this project uses, then compiles for several minutes. Later builds take up where the last one ended.' }
        elseif (Find-Tool 'winget') { 'The buttons install them with winget, in a console window (the build tools ask for administrator rights and are several GB). Then: Check again.' }
        else { 'The buttons open the pages to get them from. Of the build tools take "Desktop development with C++". Then: Check again.' })
    $kind = Get-Chip $ui.BuildKind
    $ui.BuildNote.Text = $buildNotes[$kind]
    $list = @()
    foreach ($k in 'diag', 'release') {
        $name = $(if ($k -eq 'diag') { 'Diagnostics' } else { 'Release' })
        if (Test-Built $k) {
            $made = (Get-Item -LiteralPath (Get-Victory $k)).LastWriteTime
            $old = $script:sourceTime -and $made.ToUniversalTime() -lt $script:sourceTime
            $list += @{ ok = $(if ($old) { 'warn' } else { $true }); text = "$name`: built $($made.ToString('yyyy-MM-dd HH:mm'))$(if ($old) { ', older than the source: build it again' })" }
        } else { $list += @{ ok = $null; text = "$name`: not built yet" } }
    }
    Show-Checks $ui.BuildChecks $list
    $ui.BuildBtn.IsEnabled = [bool]$cargo -and -not $busy -and -not $running
    $ui.BuildBtn.Content = $(if (Test-Built $kind) { 'Build again' } else { 'Build' })
    $ui.StopBtn.IsEnabled = $busy
    $ui.PullBtn.IsEnabled = -not $busy -and -not $running
    if ($running -and -not $busy) { $ui.TaskNote.Text = 'The title is running: no build while it does (the compiler takes the memory the title needs).' }
    $built = @('diag', 'release' | Where-Object { Test-Built $_ })
    Set-Step 2 ([bool]$built) $(if ($busy) { 'working...' } elseif ($built) { ($built | ForEach-Object { if ($_ -eq 'diag') { 'diagnostics' } else { $_ } }) -join ' and ' } elseif (-not $cargo -or -not $msvc) { 'tools to install' } else { 'not built yet' })
}
function Update-Play {
    if (-not $script:loading) {
        $state.exe = $ui.ExeBox.Text.Trim().Trim('"')
        $state.preset = Get-Chip $ui.Preset; $state.console = Get-Chip $ui.ConsoleKind; $state.fsr = Get-Chip $ui.Fsr; $state.build = Get-Chip $ui.RunBuild
        $state.rt = [bool]$ui.RtBox.IsChecked; $state.framegen = [bool]$ui.FgBox.IsChecked; $state.warm = [bool]$ui.WarmBox.IsChecked
        $state.record = [bool]$ui.RecordBox.IsChecked; $state.log = [bool]$ui.LogBox.IsChecked; $state.panel = [bool]$ui.PanelBox.IsChecked
        $state.kbm = [bool]$ui.KbmBox.IsChecked; $state.borderless = [bool]$ui.BorderlessBox.IsChecked; $state.menus60 = [bool]$ui.Menus60Box.IsChecked
        $state.more = $ui.MoreBox.Text
    }
    $ui.PresetNote.Text = $presetNotes[$state.preset]
    $checks = Get-RunChecks
    Show-Checks $ui.RunChecks $checks.list
    $ui.PlayBtn.IsEnabled = -not $checks.stop
    $ui.WarmBtn.IsEnabled = -not $checks.stop
    $ui.AllBtn.IsEnabled = -not $checks.stop
    $ui.CmdBox.Text = Get-PlayCommand
    Set-Step 3 $false $(if (Test-Running) { 'running' } elseif ($checks.stop) { '' } else { 'ready' })
    Save-State
}
function Update-All { Update-Paths; Update-Build; Update-Play }
function Show-Page([int]$n) {
    foreach ($i in 1..3) { $ui["Page$i"].Visibility = $(if ($i -eq $n) { 'Visible' } else { 'Collapsed' }) }
    $ui["Step$n"].IsChecked = $true
}

# ---------- doing it ----------
# A command whose output shows in the dark pane of step 2: it writes to a file the timer reads.
function Start-Task([string]$Label, [string]$CommandLine, [scriptblock]$Done) {
    [void](New-Item -ItemType Directory -Force (Join-Path $root 'target'))
    $log = Join-Path $root 'target\launcher-task.log'
    [IO.File]::WriteAllText($log, '')
    $psi = New-Object System.Diagnostics.ProcessStartInfo
    $psi.FileName = $env:ComSpec
    $psi.Arguments = "/d /s /c `"$CommandLine > `"$log`" 2>&1`""
    $psi.WorkingDirectory = $root; $psi.UseShellExecute = $false; $psi.CreateNoWindow = $true
    $psi.EnvironmentVariables['CARGO_TERM_COLOR'] = 'never'
    $psi.EnvironmentVariables['PATH'] = "$env:USERPROFILE\.cargo\bin;$env:PATH"
    $ui.TaskOut.Text = "> $CommandLine`r`n"
    $script:task = @{ process = [Diagnostics.Process]::Start($psi); log = $log; at = 0L; done = $Done; label = $Label; since = Get-Date }
    $ui.TaskBar.Visibility = 'Visible'; $ui.TaskBar.IsIndeterminate = $true
    Update-Build
}
function Read-Task {
    $t = $script:task
    if (-not $t) { return }
    # (Asked before the read: what it wrote last is then in the file.)
    $ended = $t.process.HasExited
    try {
        $file = New-Object IO.FileStream($t.log, [IO.FileMode]::Open, [IO.FileAccess]::Read, [IO.FileShare]'ReadWrite, Delete')
        try {
            if ($file.Length -gt $t.at) {
                $file.Position = $t.at
                $bytes = New-Object byte[] ($file.Length - $t.at)
                $got = $file.Read($bytes, 0, $bytes.Length)
                $text = [Text.Encoding]::UTF8.GetString($bytes, 0, $got) -replace "(?<!`r)`n", "`r`n"
                $ui.TaskOut.AppendText($text)
                $ui.TaskOut.ScrollToEnd()
                $t.at += $got
            }
        } finally { $file.Dispose() }
    } catch { if ($ended) { $ui.TaskOut.AppendText("(What it wrote could not be read: $($_.Exception.Message) It is in $($t.log).)`r`n") } }
    $took = (Get-Date) - $t.since
    $ui.TaskNote.Text = "$($t.label): $([int]$took.TotalMinutes) min $($took.Seconds) s"
    if ($ended) {
        $code = $t.process.ExitCode
        $script:task = $null
        $ui.TaskBar.IsIndeterminate = $false; $ui.TaskBar.Visibility = 'Hidden'
        $ui.TaskNote.Text = "$($t.label): $(if ($code -eq 0) { 'done' } else { "ended with exit code $code; the last lines say why" }) after $([int]$took.TotalMinutes) min $($took.Seconds) s."
        Read-SourceTime
        & $t.done $code
        Update-All
    }
}
function Read-SourceTime {
    # The newest file a build is made from, by the time it was written here (a pull writes the
    # files it changes; a commit's own date says nothing of when it arrived). A newer README is
    # no reason to build again.
    $script:sourceTime = $null
    try {
        $files = @(Get-ChildItem -LiteralPath (Join-Path $root 'crates'), (Join-Path $root 'apps') -Recurse -File -Include '*.rs', '*.toml' -ErrorAction SilentlyContinue)
        $files += @(Get-Item -LiteralPath (Join-Path $root 'Cargo.toml'), (Join-Path $root 'Cargo.lock') -ErrorAction SilentlyContinue)
        $newest = $files | Sort-Object LastWriteTimeUtc -Descending | Select-Object -First 1
        if ($newest) { $script:sourceTime = $newest.LastWriteTimeUtc }
    } catch { }
    $git = Find-Tool 'git'
    if (-not $git -or -not (Test-Path -LiteralPath (Join-Path $root '.git'))) { return }
    try {
        $short = & $git -C $root rev-parse --short HEAD 2>$null
        if ($short) { $ui.CommitText.Text = "source $short" }
    } catch { }
}
function Start-Build {
    if (Test-Running) { return }
    $script:building = Get-Chip $ui.BuildKind
    $cargo = Find-Tool 'cargo'
    # README.md, "How to run it": the two builds.
    $line = if ($script:building -eq 'release') { "`"$cargo`" build --locked --release -p victory" } else { "`"$cargo`" build --locked --profile diag -p victory --features diagnostics" }
    Start-Task "Building ($script:building)" $line {
        param($code)
        # What was just built is what the next start runs.
        if ($code -eq 0) { Set-Chip $ui.RunBuild $script:building }
    }
}
# A console window of its own for what must be seen and may ask for something.
function Start-Console([string]$Script) {
    $encoded = [Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes($Script))
    Start-Process -FilePath 'powershell.exe' -WorkingDirectory $root -ArgumentList '-NoProfile', '-ExecutionPolicy', 'Bypass', '-EncodedCommand', $encoded
}
function Start-Play([switch]$WarmOnly, [switch]$All) {
    Update-Play
    if ((Get-RunChecks).stop) { return }
    if ($state.log) { [void](New-Item -ItemType Directory -Force (Join-Path $root 'target\logs')) }
    $line = Get-PlayCommand -WarmOnly:$WarmOnly -All:$All -LogName (Get-Date -Format 'yyyyMMdd-HHmmss')
    # The command is the first line of what the console shows and of the log, so a log says
    # what it is a run of.
    $tee = $line.IndexOf(' *>&1 | Tee-Object ')
    $run = if ($tee -lt 0) { "Write-Host $(Quote $line); & .\$line" }
        else { "& { Write-Host $(Quote $line); & .\$($line.Substring(0, $tee)) }$($line.Substring($tee))" }
    Start-Console ("`$Host.UI.RawUI.WindowTitle = 'VIctory'; Set-Location -LiteralPath $(Quote $root); " +
        "$run; Write-Host ''; [void](Read-Host 'It has ended. Enter closes this window')")
}
function Select-Folder($box, [string]$what) {
    $dialog = New-Object System.Windows.Forms.FolderBrowserDialog
    $dialog.Description = $what
    $now = $box.Text.Trim().Trim('"')
    if ($now -and (Test-Path -LiteralPath $now)) { $dialog.SelectedPath = $now }
    if ($dialog.ShowDialog() -eq 'OK') { $box.Text = $dialog.SelectedPath; Confirm-Paths }
}
function Confirm-Paths {
    $wrong = Save-Paths
    if ($wrong) { $ui.PathsNote.Text = $wrong -join ' '; $ui.PathsNote.Foreground = $window.Resources['Bad'] }
    else {
        $ui.PathsNote.Foreground = $window.Resources['Muted']
        $ui.PathsNote.Text = $(if (Test-Path -LiteralPath $tomlPath) { "Your folders are kept in victory.toml in this folder$(if ($env:VICTORY_GAME_DIR -or $env:VICTORY_FIDELITYFX_DIR -or $env:VICTORY_CACHE_DIR -or $env:VICTORY_DATA_DIR) { '; a VICTORY_..._DIR environment variable of yours wins over it' })." } else { '' })
    }
    Update-All
}

# ---------- the window ----------
$window = [Windows.Markup.XamlReader]::Parse($xaml)
$ui = @{}
foreach ($m in [regex]::Matches($xaml, 'x:Name="(\w+)"')) { $ui[$m.Groups[1].Value] = $window.FindName($m.Groups[1].Value) }
$window.Dispatcher.add_UnhandledException({
    param($sender, $e)
    [void][Windows.MessageBox]::Show("Something went wrong in the launcher:`r`n`r`n$($e.Exception.Message)", 'UM-Launcher')
    $e.Handled = $true
})

$script:loading = $true
$script:task = $null
$toml = Read-Toml
$ui.FfxBox.Text = [string]$toml['fidelityfx_dir']
$ui.CacheBox.Text = [string]$toml['cache_dir']
$ui.DataBox.Text = [string]$toml['data_dir']
if (-not $state.exe -and $toml['game_dir'] -and (Test-Path -LiteralPath $toml['game_dir'] -PathType Container)) {
    # A folder named by hand before there was a launcher: the title's executable is the large one.
    $largest = Get-ChildItem -LiteralPath $toml['game_dir'] -File -Filter '*.exe' -ErrorAction SilentlyContinue | Sort-Object Length -Descending | Select-Object -First 1
    if ($largest) { $state.exe = $largest.FullName }
}
if (-not $state.build -or -not (Test-Built $state.build)) {
    # (As play.ps1: the diagnostics build unless only the release one is there.)
    $state.build = $(if (-not (Test-Built 'diag') -and (Test-Built 'release')) { 'release' } else { 'diag' })
}
$ui.ExeBox.Text = [string]$state.exe
Set-Chip $ui.Preset $state.preset; Set-Chip $ui.ConsoleKind $state.console; Set-Chip $ui.Fsr $state.fsr
Set-Chip $ui.RunBuild $state.build; Set-Chip $ui.BuildKind $state.build
foreach ($pair in @(@('RtBox', 'rt'), @('FgBox', 'framegen'), @('WarmBox', 'warm'), @('RecordBox', 'record'), @('LogBox', 'log'),
        @('PanelBox', 'panel'), @('KbmBox', 'kbm'), @('BorderlessBox', 'borderless'), @('Menus60Box', 'menus60'))) {
    $ui[$pair[0]].IsChecked = [bool]$state[$pair[1]]
}
$ui.MoreBox.Text = [string]$state.more
$admin = New-Object Security.Principal.WindowsPrincipal([Security.Principal.WindowsIdentity]::GetCurrent())
if ($admin.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) { $ui.AdminNote.Visibility = 'Visible' }
if ((Find-Tool 'git') -and (Test-Path -LiteralPath (Join-Path $root '.git'))) { $ui.PullBtn.Visibility = 'Visible' }
Read-SourceTime
Update-All
$ui.PathsNote.Text = $(if (Test-Path -LiteralPath $tomlPath) { 'Your folders are kept in victory.toml in this folder.' } else { '' })
$script:loading = $false

foreach ($n in 1..3) { $ui["Step$n"].Tag = $n; $ui["Step$n"].Add_Checked({ param($sender, $e) Show-Page ([int]$sender.Tag); Update-All }) }
$ui.ToBuild.Add_Click({ Confirm-Paths; Show-Page 2 })
$ui.ExeBrowse.Add_Click({
    $dialog = New-Object Microsoft.Win32.OpenFileDialog
    $dialog.Title = "The title's executable"; $dialog.Filter = 'Executables (*.exe)|*.exe'
    $now = $ui.ExeBox.Text.Trim().Trim('"')
    if ($now -and (Test-Path -LiteralPath (Split-Path $now))) { $dialog.InitialDirectory = Split-Path $now }
    if ($dialog.ShowDialog($window)) { $ui.ExeBox.Text = $dialog.FileName; Confirm-Paths }
})
$ui.FfxBrowse.Add_Click({ Select-Folder $ui.FfxBox "The folder with AMD's FidelityFX libraries" })
$ui.CacheBrowse.Add_Click({ Select-Folder $ui.CacheBox 'The folder for the cache (shaders, pipelines, prepared images)' })
$ui.DataBrowse.Add_Click({ Select-Folder $ui.DataBox 'The folder for what the title saves' })
foreach ($box in 'ExeBox', 'FfxBox', 'CacheBox', 'DataBox') { $ui[$box].Add_LostFocus({ if (-not $script:loading) { Confirm-Paths } }) }
$ui.FfxWeb.Add_Click({ Start-Process 'https://github.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK/tree/v2.4.0/Kits/FidelityFX/signedbin' })
$ui.ReadmeBtn.Add_Click({ Start-Process (Join-Path $root 'README.md') })
$ui.ShortcutBtn.Add_Click({
    $shell = New-Object -ComObject WScript.Shell
    $link = $shell.CreateShortcut((Join-Path ([Environment]::GetFolderPath('Desktop')) 'UM-Launcher.lnk'))
    $link.TargetPath = Join-Path $env:SystemRoot 'System32\WindowsPowerShell\v1.0\powershell.exe'
    $link.Arguments = "-NoProfile -ExecutionPolicy Bypass -STA -WindowStyle Hidden -File `"$(Join-Path $root 'scripts\launcher.ps1')`""
    $link.WorkingDirectory = $root; $link.Description = 'Set up, build and start VIctory'
    $link.Save()
    [void][Windows.MessageBox]::Show('A shortcut named "UM-Launcher" is on your desktop. Make it again if you move this folder.', 'UM-Launcher')
})

$ui.NeedAgain.Add_Click({ Update-All })
$ui.GetRust.Add_Click({
    if (Find-Tool 'winget') { Start-Console "winget install --id Rustlang.Rustup -e --source winget;Write-Host ''; [void](Read-Host 'Enter closes this window; then press Check again')" }
    else { Start-Process 'https://rustup.rs' }
})
$ui.GetMsvc.Add_Click({
    if (Find-Tool 'winget') { Start-Console "winget install --id Microsoft.VisualStudio.2022.BuildTools -e --source winget --override '--passive --wait --add Microsoft.VisualStudio.Workload.VCTools --includeRecommended'; Write-Host ''; [void](Read-Host 'Enter closes this window; then press Check again')" }
    else { Start-Process 'https://visualstudio.microsoft.com/visual-cpp-build-tools/' }
})
foreach ($chip in $ui.BuildKind.Children) { $chip.Add_Checked({ if (-not $script:loading) { Update-Build } }) }
$ui.BuildBtn.Add_Click({ Start-Build })
$ui.StopBtn.Add_Click({ if ($script:task) { & taskkill.exe /PID $script:task.process.Id /T /F | Out-Null } })
$ui.PullBtn.Add_Click({ Start-Task 'Getting the newest source' "`"$(Find-Tool 'git')`" pull --ff-only" { param($code) } })

foreach ($panel in 'Preset', 'ConsoleKind', 'Fsr', 'RunBuild') { foreach ($chip in $ui[$panel].Children) { $chip.Add_Checked({ if (-not $script:loading) { Update-Play } }) } }
foreach ($box in 'RtBox', 'FgBox', 'WarmBox', 'RecordBox', 'LogBox', 'PanelBox', 'KbmBox', 'BorderlessBox', 'Menus60Box') {
    $ui[$box].Add_Click({ Update-Play })
}
$ui.MoreBox.Add_TextChanged({ if (-not $script:loading) { Update-Play } })
$ui.PlayBtn.Add_Click({ Start-Play })
$ui.WarmBtn.Add_Click({ Start-Play -WarmOnly })
$ui.AllBtn.Add_Click({ Start-Play -WarmOnly -All })
$ui.CopyBtn.Add_Click({ [Windows.Clipboard]::SetText($ui.CmdBox.Text) })
$ui.LogsBtn.Add_Click({
    $logs = Join-Path $root 'target\logs'
    [void](New-Item -ItemType Directory -Force $logs)
    Start-Process $logs
})

$timer = New-Object Windows.Threading.DispatcherTimer
$timer.Interval = [TimeSpan]::FromMilliseconds(600)
$script:beat = 0
$script:wasRunning = Test-Running
$timer.Add_Tick({
    Read-Task
    $script:beat++
    if ($script:beat % 4 -eq 0) {
        # A title started or ended: the buttons follow.
        $now = Test-Running
        if ($now -ne $script:wasRunning) { $script:wasRunning = $now; Update-All }
    }
})
$window.Add_Closing({
    param($sender, $e)
    if ($script:task) {
        if ([Windows.MessageBox]::Show("$($script:task.label) is still going on. Stop it and close?", 'UM-Launcher', 'YesNo') -ne 'Yes') { $e.Cancel = $true; return }
        & taskkill.exe /PID $script:task.process.Id /T /F | Out-Null
    }
    $timer.Stop()
})

# The first step that is not done yet is the one shown.
$first = if (-not (Get-ExeChecks).good) { 1 } elseif (-not ((Test-Built 'diag') -or (Test-Built 'release'))) { 2 } else { 3 }

if ($Shot) {
    [void](New-Item -ItemType Directory -Force $Shot)
    $window.WindowStartupLocation = 'Manual'; $window.Left = -20000; $window.Top = 0; $window.ShowActivated = $false; $window.ShowInTaskbar = $false
    $window.Show()
    foreach ($n in 1..3) {
        Show-Page $n
        $window.Dispatcher.Invoke([Action] { }, [Windows.Threading.DispatcherPriority]::ContextIdle)
        $picture = New-Object Windows.Media.Imaging.RenderTargetBitmap([int]$ui.Root.ActualWidth, [int]$ui.Root.ActualHeight, 96, 96, [Windows.Media.PixelFormats]::Pbgra32)
        $picture.Render($ui.Root)
        $encoder = New-Object Windows.Media.Imaging.PngBitmapEncoder
        $encoder.Frames.Add([Windows.Media.Imaging.BitmapFrame]::Create($picture))
        $out = [IO.File]::Create((Join-Path $Shot "launcher-$n.png"))
        try { $encoder.Save($out) } finally { $out.Dispose() }
    }
    $window.Close()
    "first step shown: $first"
    exit 0
}
Show-Page $first
$timer.Start()
[void]$window.ShowDialog()
