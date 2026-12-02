terraform {
  backend "local" {
    path = "state/custom.tfstate"
  }
}

resource "terraform_data" "kept" {
  input = "keep-v1"
}

resource "terraform_data" "updated" {
  input = "before"
}

resource "terraform_data" "removed" {
  input = "obsolete"
}
