FROM localhost/kumaui-dev-gcc
RUN dnf -y install pkgconf-pkg-config fontconfig-devel freetype-devel libxkbcommon-devel pam-devel \
  libavcodec-free-devel libavformat-free-devel libavutil-free-devel libswscale-free-devel \
  libswresample-free-devel clang-devel \
  poppler-utils \
  && dnf clean all
