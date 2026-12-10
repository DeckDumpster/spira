# cold-overlap-check

Raises `incident:pressure-cold-overlap` once two or more cold builds have held the cold-build pool
while io PSI `full avg60` stood at or above `SPIRA_PSI_FULL_AVG60` for `SPIRA_PSI_SUSTAIN_SECS`:
the admission that serialises cold builds was bypassed or raised past what the box bears. It
clears once fewer than two run or the pressure falls.

`source-disk` reads the io PSI file under `SPIRA_PSI_DIR` and the cold pool's occupancy. Either
unreadable raises and clears nothing. It carries only its conditions.
