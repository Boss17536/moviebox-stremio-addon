\# Windows On-Demand Stremio Launcher



The Windows on-demand launcher optionally starts the MovieBox Stremio addon when Stremio is launched and stops the addon when Stremio closes.



\## Features



\- Automatically detects the MovieBox addon and Stremio executables.

\- Prompts for executable locations when automatic detection fails.

\- Modifies an existing Stremio shortcut instead of creating a duplicate.

\- Starts the MovieBox addon only when it is not already running.

\- Starts Stremio and monitors its lifecycle.

\- Stops only the MovieBox process started by the launcher.

\- Preserves and restores the original Stremio shortcut configuration.

\- Backs up and restores the existing MovieBox Windows Startup shortcut.

\- Includes a restore utility to undo the configuration.



\## Setup



1\. Install MovieBox using the existing Windows installer.

2\. Close Stremio before configuring the launcher.

3\. Run `setup-stremio-launcher.bat`.

4\. Follow the prompts to select the MovieBox executable, Stremio executable, and existing Stremio shortcut if automatic detection fails.



The setup utility backs up the original shortcut before modifying it.



\## Usage



Launch Stremio using the modified original shortcut.



The launcher starts MovieBox if necessary, opens Stremio, and waits for the Stremio session to end. It then stops only the MovieBox process it started.



A MovieBox process that was already running before the launcher started is left untouched.



\## Restore



Run `restore-stremio-shortcut.bat` to restore the original shortcut and the backed-up MovieBox Startup shortcut.



\## Compatibility



This is an optional Windows feature. It does not change the default behaviour of the existing installers or affect Linux, macOS, or Android installations.

