# A stopped or never-started backup is reported

- `world start` enables and starts every timer the installer enables (both backup timers and the watchdog), and leaves a suspended one. `doctor` fails on one that is missing, disabled or not running.
- The backup mail now goes out each time a store newly falls behind, not once until all are fresh, and covers the test registry. Its stored state gains the value `Late`, naming the stores already mailed about; an earlier release cannot read it.
