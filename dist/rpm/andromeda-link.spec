# Packages release binaries already built on the target Fedora, with the same files as dist/deb/build-deb.sh.
# Build: rpmbuild -bb dist/rpm/andromeda-link.spec --define "linkroot $PWD" --define "linkbin $CARGO_TARGET_DIR/release" \
#   --define "linkversion 0~r$(git rev-list --count HEAD).g$(git rev-parse --short HEAD)"
Name:           andromeda-link
Version:        %{linkversion}
Release:        1%{?dist}
Summary:        Andromeda Link: phone and desktop continuity
License:        GPL-3.0-or-later
Requires:       dbus fuse3 gstreamer1-plugins-base gstreamer1-plugins-good gstreamer1-plugins-bad-free pipewire-gstreamer
# Below 1 is the old Qt app package; the Andromeda Link window (2026.x) keeps the name.
Obsoletes:      andromeda-link-app < 1
Recommends:     andromeda-link-window
Suggests:       bluez NetworkManager iw v4l2loopback
%global debug_package %{nil}

%description
Clipboard, notifications, media, files, texts, and screen mirroring between an Android phone and the desktop.

%install
for b in andromeda-linkd andromeda-link-mount andromeda-link-session andromeda-link-touchpad; do
  install -Dm755 %{linkbin}/$b %{buildroot}%{_bindir}/$b
done
for s in andromeda-linkd andromeda-link-mount andromeda-link-session; do
  install -Dm644 %{linkroot}/dist/$s.service %{buildroot}%{_userunitdir}/$s.service
  install -d %{buildroot}%{_userunitdir}/graphical-session.target.wants
  ln -s ../$s.service %{buildroot}%{_userunitdir}/graphical-session.target.wants/$s.service
done
install -Dm644 %{linkroot}/dist/org.andromeda.Link1.service %{buildroot}%{_datadir}/dbus-1/services/org.andromeda.Link1.service
install -Dm644 %{linkroot}/api/org.andromeda.Link1.xml %{buildroot}%{_datadir}/dbus-1/interfaces/org.andromeda.Link1.xml
install -Dm644 %{linkroot}/dist/andromeda-link.ufw %{buildroot}%{_sysconfdir}/ufw/applications.d/andromeda-link
install -Dm644 %{linkroot}/dist/andromeda-link.firewalld.xml %{buildroot}%{_prefix}/lib/firewalld/services/andromeda-link.xml
install -Dm644 %{linkroot}/dist/andromeda-link-localsend.firewalld.xml \
  %{buildroot}%{_prefix}/lib/firewalld/services/andromeda-link-localsend.xml
install -Dm644 %{linkroot}/dist/60-andromeda-link-bluetooth.conf \
  %{buildroot}%{_datadir}/wireplumber/wireplumber.conf.d/60-andromeda-link-bluetooth.conf
for s in andromeda-link-touchpad.socket andromeda-link-touchpad@.service; do
  install -Dm644 %{linkroot}/dist/$s %{buildroot}%{_prefix}/lib/systemd/system/$s
done
install -d %{buildroot}%{_prefix}/lib/systemd/system/sockets.target.wants
ln -s ../andromeda-link-touchpad.socket %{buildroot}%{_prefix}/lib/systemd/system/sockets.target.wants/
install -Dm644 %{linkroot}/dist/andromeda-link-camera.service %{buildroot}%{_prefix}/lib/systemd/system/andromeda-link-camera.service
install -d %{buildroot}%{_prefix}/lib/systemd/system/multi-user.target.wants
ln -s ../andromeda-link-camera.service %{buildroot}%{_prefix}/lib/systemd/system/multi-user.target.wants/
install -Dm755 %{linkroot}/dist/andromeda-link-wifi-power-save %{buildroot}%{_prefix}/lib/andromeda-link/wifi-power-save
install -Dm644 %{linkroot}/dist/org.andromeda.link.wifi-power-save.policy \
  %{buildroot}%{_datadir}/polkit-1/actions/org.andromeda.link.wifi-power-save.policy
cp -r %{linkroot}/dist/icons %{buildroot}%{_datadir}/
install -Dm644 %{linkroot}/LICENSE %{buildroot}%{_licensedir}/%{name}/LICENSE

# Phones reach the daemon only through the firewall; open whichever of firewalld and ufw runs.
%post
systemctl start andromeda-link-camera.service andromeda-link-touchpad.socket 2> /dev/null || true
# An older version gave /dev/uinput to the user at the screen, by a rule that is gone.
udevadm control --reload 2> /dev/null && setfacl -b /dev/uinput 2> /dev/null || true
if command -v firewall-cmd > /dev/null && firewall-cmd --state > /dev/null 2>&1; then
  firewall-cmd --reload > /dev/null 2>&1 || :
  firewall-cmd --permanent --add-service=andromeda-link > /dev/null 2>&1 && firewall-cmd --reload > /dev/null 2>&1 ||
    echo "firewalld: phones cannot pair until you run: sudo firewall-cmd --permanent --add-service=andromeda-link"
fi
if command -v ufw > /dev/null && ufw status 2> /dev/null | grep -q '^Status: active'; then
  ufw allow 'Andromeda Link' > /dev/null 2>&1 || echo "ufw: phones cannot pair until you run: sudo ufw allow 'Andromeda Link'"
fi
:

%files
%license %{_licensedir}/%{name}/LICENSE
%{_bindir}/andromeda-linkd
%{_bindir}/andromeda-link-mount
%{_bindir}/andromeda-link-session
%{_bindir}/andromeda-link-touchpad
%{_userunitdir}/*.service
%{_userunitdir}/graphical-session.target.wants/*.service
%{_datadir}/dbus-1/services/org.andromeda.Link1.service
%{_datadir}/dbus-1/interfaces/org.andromeda.Link1.xml
%config(noreplace) %{_sysconfdir}/ufw/applications.d/andromeda-link
%{_prefix}/lib/firewalld/services/andromeda-link*.xml
%{_datadir}/wireplumber/wireplumber.conf.d/60-andromeda-link-bluetooth.conf
%{_prefix}/lib/systemd/system/andromeda-link-touchpad.socket
%{_prefix}/lib/systemd/system/andromeda-link-touchpad@.service
%{_prefix}/lib/systemd/system/sockets.target.wants/andromeda-link-touchpad.socket
%{_prefix}/lib/systemd/system/andromeda-link-camera.service
%{_prefix}/lib/systemd/system/multi-user.target.wants/andromeda-link-camera.service
%{_prefix}/lib/andromeda-link/wifi-power-save
%{_datadir}/polkit-1/actions/org.andromeda.link.wifi-power-save.policy
%{_datadir}/icons/hicolor/*/apps/org.andromeda.Link*
