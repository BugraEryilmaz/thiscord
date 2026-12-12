# Transport image for the VPS deploy script, not a runtime image: production runs
# the backend under systemd (infra/vps/thiscord.service). The build context is the
# assembled release bundle: both executables, admin/, app/, welcome/ and COMMIT.
FROM scratch
COPY . /bundle/
# Only lets `docker create` make a container to copy /bundle out of; never started.
CMD ["/bundle/thiscord-backend"]
