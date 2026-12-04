"""M0 spike Q9: write the current time to a file once a second."""
import sys, time

path, n = sys.argv[1], int(sys.argv[2])
for _ in range(n):
    with open(path, "w") as f:
        f.write(str(time.time()))
    time.sleep(1)
